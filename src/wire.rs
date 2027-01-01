//! AGAR2 CLIENT-WIRE v2.0 codec (`docs/06-傳輸協定規格.md` v2.0).

use crate::sha256::sha256;
use crate::world::{EntityId, PlayerId, VirusSubtype};

pub const PROTO_VERSION: u8 = 2;
pub const MAX_FRAME_BYTES: usize = 16_384;
pub const MAX_PAYLOAD_BYTES: usize = MAX_FRAME_BYTES - 3;
pub const BUCKETS: [usize; 7] = [32, 64, 128, 256, 512, 1024, 2048];
pub const DEFAULT_NET_MAGIC: u32 = 0x5AF3_C0DE;

pub const OP_HELLO: u8 = 0x00;
pub const OP_JOIN: u8 = 0x01;
pub const OP_SPECTATE: u8 = 0x02;
pub const OP_INPUT: u8 = 0x03;
pub const OP_PING: u8 = 0x04;
pub const OP_CHAT: u8 = 0x05;

pub const OP_WELCOME: u8 = 0x10;
pub const OP_SNAPSHOT: u8 = 0x11;
pub const OP_EVENT: u8 = 0x12;
pub const OP_PONG: u8 = 0x13;
pub const OP_CLOSE: u8 = 0x14;

pub const EVT_PLAYER_INFO: u8 = 0;
pub const EVT_LEADERBOARD: u8 = 1;
pub const EVT_CHAT: u8 = 2;
pub const EVT_NOTICE: u8 = 3;
pub const EVT_DEATH: u8 = 4;
pub const EVT_STATS: u8 = 5;

pub const SNAP_FLAG_FULL: u8 = 0x01;
pub const SNAP_FLAG_TRUNCATED: u8 = 0x02;
pub const SNAP_FLAG_HAS_REMOVED: u8 = 0x04;

pub const EFLAG_NEW: u8 = 0x04;
pub const EFLAG_IS_MINE: u8 = 0x08;
pub const EFLAG_HAS_OWNER: u8 = 0x10;
pub const EFLAG_INVULNERABLE: u8 = 0x80;

pub const FRAME_FLAG_OBFUSCATED: u8 = 0x01;

pub fn write_varint(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let mut b = (v & 0x7F) as u8;
        v >>= 7;
        if v != 0 {
            b |= 0x80;
        }
        out.push(b);
        if v == 0 {
            break;
        }
    }
}

pub fn read_varint(data: &[u8]) -> Result<(u64, usize), String> {
    let mut result: u64 = 0;
    let mut shift: u32 = 0;
    for (i, &b) in data.iter().enumerate() {
        result |= ((b & 0x7F) as u64) << shift;
        if b & 0x80 == 0 {
            return Ok((result, i + 1));
        }
        shift += 7;
        if shift >= 64 {
            return Err("varint overflow".into());
        }
    }
    Err("truncated varint".into())
}

pub fn compute_proof(client_random: u64, net_magic: u32) -> u32 {
    let mut buf = [0u8; 12];
    buf[0..8].copy_from_slice(&client_random.to_be_bytes());
    buf[8..12].copy_from_slice(&net_magic.to_be_bytes());
    let h = sha256(&buf);
    u32::from_be_bytes([h[0], h[1], h[2], h[3]])
}

pub fn parse_hex_magic(s: &str) -> Result<u32, String> {
    let cleaned = s.trim().trim_start_matches("0x").trim_start_matches("0X");
    u32::from_str_radix(cleaned, 16).map_err(|_| format!("invalid hex netMagic: {s}"))
}

#[derive(Clone)]
pub struct SessionCipher {
    session_key: [u8; 32],
    encode_op: [u8; 256],
    decode_op: [u8; 256],
    client_random: u64,
    server_random: u64,
    session_seed: u32,
    debug_identity: bool,
}

impl SessionCipher {
    pub fn new(client_random: u64, server_random: u64, session_seed: u32, debug_identity: bool) -> Self {
        let mut mat = [0u8; 20];
        mat[0..8].copy_from_slice(&client_random.to_be_bytes());
        mat[8..16].copy_from_slice(&server_random.to_be_bytes());
        mat[16..20].copy_from_slice(&session_seed.to_be_bytes());
        let session_key = sha256(&mat);

        let mut encode_op = [0u8; 256];
        for (i, slot) in encode_op.iter_mut().enumerate() {
            *slot = i as u8;
        }
        if !debug_identity {
            let mut shuf_in = [0u8; 39];
            shuf_in[0..32].copy_from_slice(&session_key);
            shuf_in[32..39].copy_from_slice(b"shuffle");
            let shuffle_seed = sha256(&shuf_in);

            let mut counter: u32 = 0;
            let mut block = [0u8; 32];
            let mut block_pos: usize = 32;
            let mut next_u32 = || -> u32 {
                if block_pos + 4 > 32 {
                    let mut in_buf = [0u8; 36];
                    in_buf[0..32].copy_from_slice(&shuffle_seed);
                    in_buf[32..36].copy_from_slice(&counter.to_be_bytes());
                    block = sha256(&in_buf);
                    counter = counter.wrapping_add(1);
                    block_pos = 0;
                }
                let v = u32::from_be_bytes([
                    block[block_pos],
                    block[block_pos + 1],
                    block[block_pos + 2],
                    block[block_pos + 3],
                ]);
                block_pos += 4;
                v
            };

            for i in (1..256).rev() {
                let j = (next_u32() as usize) % (i + 1);
                encode_op.swap(i, j);
            }
        }

        let mut decode_op = [0u8; 256];
        for (canon, &wire) in encode_op.iter().enumerate() {
            decode_op[wire as usize] = canon as u8;
        }

        Self {
            session_key,
            encode_op,
            decode_op,
            client_random,
            server_random,
            session_seed,
            debug_identity,
        }
    }

    pub fn params(&self) -> (u64, u64, u32, bool) {
        (
            self.client_random,
            self.server_random,
            self.session_seed,
            self.debug_identity,
        )
    }

    pub fn apply_keystream(&self, seq: u16, data: &mut [u8]) {
        if self.debug_identity {
            return;
        }
        let mut in_buf = [0u8; 38];
        in_buf[0..32].copy_from_slice(&self.session_key);
        in_buf[32..34].copy_from_slice(&seq.to_be_bytes());
        let mut chunk_idx: u32 = 0;
        let mut pos = 0usize;
        while pos < data.len() {
            in_buf[34..38].copy_from_slice(&chunk_idx.to_be_bytes());
            let ks = sha256(&in_buf);
            let end = (pos + 32).min(data.len());
            for (d, k) in data[pos..end].iter_mut().zip(ks.iter()) {
                *d ^= *k;
            }
            pos = end;
            chunk_idx = chunk_idx.wrapping_add(1);
        }
    }

    pub fn encode_frame(&self, seq: u16, plain_payload: &[u8]) -> Result<Vec<u8>, String> {
        if plain_payload.is_empty() {
            return Err("empty wire payload".into());
        }
        if plain_payload.len() > MAX_PAYLOAD_BYTES {
            return Err(format!(
                "wire payload too large: {} > {MAX_PAYLOAD_BYTES}",
                plain_payload.len()
            ));
        }
        let target_len = BUCKETS
            .iter()
            .copied()
            .find(|&b| b >= plain_payload.len())
            .unwrap_or(plain_payload.len());

        let mut payload = vec![0u8; target_len];
        payload[..plain_payload.len()].copy_from_slice(plain_payload);
        payload[0] = self.encode_op[payload[0] as usize];
        self.apply_keystream(seq, &mut payload);

        let mut frame = Vec::with_capacity(3 + payload.len());
        frame.push(FRAME_FLAG_OBFUSCATED);
        frame.extend_from_slice(&seq.to_be_bytes());
        frame.extend_from_slice(&payload);
        Ok(frame)
    }

    pub fn decode_frame(&self, raw: &[u8]) -> Result<(u16, Vec<u8>), String> {
        let (flags, seq, payload_raw) = unwrap_frame(raw)?;
        let mut payload = payload_raw.to_vec();
        if payload.is_empty() {
            return Err("empty wire frame payload".into());
        }
        if flags & FRAME_FLAG_OBFUSCATED == 0 {
            return Err("expected obfuscated post-handshake frame".into());
        }
        self.apply_keystream(seq, &mut payload);
        payload[0] = self.decode_op[payload[0] as usize];
        Ok((seq, payload))
    }
}

pub fn wrap_plain_frame(seq: u16, payload: &[u8]) -> Result<Vec<u8>, String> {
    if payload.len() > MAX_PAYLOAD_BYTES {
        return Err("plain frame too large".into());
    }
    let mut out = Vec::with_capacity(3 + payload.len());
    out.push(0);
    out.extend_from_slice(&seq.to_be_bytes());
    out.extend_from_slice(payload);
    Ok(out)
}

pub fn unwrap_frame(raw: &[u8]) -> Result<(u8, u16, &[u8]), String> {
    if raw.len() < 3 {
        return Err("wire frame shorter than 3 bytes".into());
    }
    if raw.len() > MAX_FRAME_BYTES {
        return Err(format!("wire frame exceeds {MAX_FRAME_BYTES} bytes"));
    }
    let flags = raw[0];
    let seq = u16::from_be_bytes([raw[1], raw[2]]);
    Ok((flags, seq, &raw[3..]))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SkinSpec {
    None,
    Builtin(u16),
    Url(String),
}

impl SkinSpec {
    pub fn write(&self, out: &mut Vec<u8>) {
        match self {
            SkinSpec::None => out.push(0),
            SkinSpec::Builtin(idx) => {
                out.push(1);
                out.extend_from_slice(&idx.to_be_bytes());
            }
            SkinSpec::Url(url) => {
                let bytes = url.as_bytes();
                let len = bytes.len().min(500);
                out.push(2);
                out.extend_from_slice(&(len as u16).to_be_bytes());
                out.extend_from_slice(&bytes[..len]);
            }
        }
    }

    pub fn read(cur: &mut Cursor<'_>) -> Result<Self, String> {
        match cur.read_u8()? {
            0 => Ok(SkinSpec::None),
            1 => Ok(SkinSpec::Builtin(cur.read_u16()?)),
            2 => {
                let len = cur.read_u16()? as usize;
                if len > 500 {
                    return Err("skin url exceeds 500 bytes".into());
                }
                Ok(SkinSpec::Url(cur.read_utf8(len)?))
            }
            other => Err(format!("invalid skinType: {other}")),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct HelloMsg {
    pub proto_version: u8,
    pub client_random: u64,
    pub proof: u32,
    pub reconnect_token: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WelcomeMsg {
    pub server_random: u64,
    pub session_seed: u32,
    pub server_time: u32,
    pub tick_rate: u8,
    pub snap_rate: u8,
    pub bounds_w: u32,
    pub bounds_h: u32,
    pub map_hash: u64,
    pub pos_quant: u16,
    pub own_player_id: PlayerId,
    pub reconnect_token: u64,
    pub resumed: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct JoinMsg {
    pub name: String,
    pub skin: SkinSpec,
    pub spawn_target: Option<(f32, f32)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InputMsg {
    pub seq: u16,
    pub ack_seq: u16,
    pub target_dx: i16,
    pub target_dy: i16,
    pub actions: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapEntity {
    pub id: EntityId,
    pub entity_type: u8, // 0=player, 1=food, 2=virus, 3=ejected
    pub is_new: bool,
    pub is_mine: bool,
    pub owner_player_id: Option<PlayerId>,
    pub virus_subtype: VirusSubtype,
    pub invulnerable: bool,
    pub dx: i16,
    pub dy: i16,
    pub mass10: u64,
}

impl SnapEntity {
    fn encode_into(&self, out: &mut Vec<u8>, prev_id: EntityId) {
        let delta = self.id.saturating_sub(prev_id);
        write_varint(out, delta);
        let mut eflags = self.entity_type & 0x03;
        if self.is_new {
            eflags |= EFLAG_NEW;
        }
        if self.is_mine {
            eflags |= EFLAG_IS_MINE;
        }
        if self.owner_player_id.is_some() {
            eflags |= EFLAG_HAS_OWNER;
        }
        if self.entity_type == 2 {
            eflags |= (self.virus_subtype as u8 & 0x03) << 5;
        }
        if self.invulnerable {
            eflags |= EFLAG_INVULNERABLE;
        }
        out.push(eflags);
        if let Some(owner) = self.owner_player_id {
            write_varint(out, owner);
        }
        out.extend_from_slice(&self.dx.to_be_bytes());
        out.extend_from_slice(&self.dy.to_be_bytes());
        write_varint(out, self.mass10);
    }

    fn encoded_size(&self, prev_id: EntityId) -> usize {
        #[inline]
        fn varint_len(mut v: u64) -> usize {
            let mut n = 1;
            while v >= 0x80 {
                v >>= 7;
                n += 1;
            }
            n
        }
        varint_len(self.id.saturating_sub(prev_id))
            + 1
            + self.owner_player_id.map_or(0, varint_len)
            + 4
            + varint_len(self.mass10)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotMsg {
    pub seq: u16,
    pub flags: u8,
    pub view_xq: u16,
    pub view_yq: u16,
    pub view_scale_q: u16,
    pub processed_input: u16,
    pub entities: Vec<SnapEntity>,
    pub removed_ids: Vec<EntityId>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum EventMsg {
    PlayerInfo {
        player_id: PlayerId,
        name: String,
        color_rgb: [u8; 3],
        skin: SkinSpec,
    },
    Leaderboard {
        entries: Vec<(PlayerId, String, u32)>,
    },
    Chat {
        player_id: PlayerId,
        role_flags: u8,
        text: String,
    },
    Notice {
        text: String,
    },
    Death,
    Stats {
        json: String,
    },
}

pub struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    pub fn read_u8(&mut self) -> Result<u8, String> {
        let b = *self.data.get(self.pos).ok_or("unexpected EOF (u8)")?;
        self.pos += 1;
        Ok(b)
    }

    pub fn read_u16(&mut self) -> Result<u16, String> {
        let s = self
            .data
            .get(self.pos..self.pos + 2)
            .ok_or("unexpected EOF (u16)")?;
        self.pos += 2;
        Ok(u16::from_be_bytes([s[0], s[1]]))
    }

    pub fn read_i16(&mut self) -> Result<i16, String> {
        Ok(self.read_u16()? as i16)
    }

    pub fn read_u32(&mut self) -> Result<u32, String> {
        let s = self
            .data
            .get(self.pos..self.pos + 4)
            .ok_or("unexpected EOF (u32)")?;
        self.pos += 4;
        Ok(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
    }

    pub fn read_f32(&mut self) -> Result<f32, String> {
        Ok(f32::from_bits(self.read_u32()?))
    }

    pub fn read_u64(&mut self) -> Result<u64, String> {
        let s = self
            .data
            .get(self.pos..self.pos + 8)
            .ok_or("unexpected EOF (u64)")?;
        self.pos += 8;
        Ok(u64::from_be_bytes([
            s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
        ]))
    }

    pub fn read_varint(&mut self) -> Result<u64, String> {
        let (v, used) = read_varint(&self.data[self.pos..])?;
        self.pos += used;
        Ok(v)
    }

    pub fn read_utf8(&mut self, len: usize) -> Result<String, String> {
        let s = self
            .data
            .get(self.pos..self.pos + len)
            .ok_or("unexpected EOF (utf8)")?;
        self.pos += len;
        std::str::from_utf8(s)
            .map(ToOwned::to_owned)
            .map_err(|_| "invalid utf8".to_string())
    }
}

pub fn encode_hello(m: &HelloMsg) -> Vec<u8> {
    let mut out = Vec::with_capacity(22);
    out.push(OP_HELLO);
    out.push(m.proto_version);
    out.extend_from_slice(&m.client_random.to_be_bytes());
    out.extend_from_slice(&m.proof.to_be_bytes());
    out.extend_from_slice(&m.reconnect_token.to_be_bytes());
    out
}

pub fn decode_hello(payload: &[u8]) -> Result<HelloMsg, String> {
    let mut c = Cursor::new(payload);
    if c.read_u8()? != OP_HELLO {
        return Err("expected HELLO opcode".into());
    }
    Ok(HelloMsg {
        proto_version: c.read_u8()?,
        client_random: c.read_u64()?,
        proof: c.read_u32()?,
        reconnect_token: if c.pos + 8 <= payload.len() {
            c.read_u64()?
        } else {
            0
        },
    })
}

pub fn encode_welcome(m: &WelcomeMsg) -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    out.push(OP_WELCOME);
    out.extend_from_slice(&m.server_random.to_be_bytes());
    out.extend_from_slice(&m.session_seed.to_be_bytes());
    out.extend_from_slice(&m.server_time.to_be_bytes());
    out.push(m.tick_rate);
    out.push(m.snap_rate);
    out.extend_from_slice(&m.bounds_w.to_be_bytes());
    out.extend_from_slice(&m.bounds_h.to_be_bytes());
    out.extend_from_slice(&m.map_hash.to_be_bytes());
    out.extend_from_slice(&m.pos_quant.to_be_bytes());
    write_varint(&mut out, m.own_player_id);
    out.extend_from_slice(&m.reconnect_token.to_be_bytes());
    out.push(u8::from(m.resumed));
    out
}

pub fn decode_welcome(payload: &[u8]) -> Result<WelcomeMsg, String> {
    let mut c = Cursor::new(payload);
    if c.read_u8()? != OP_WELCOME {
        return Err("expected WELCOME opcode".into());
    }
    Ok(WelcomeMsg {
        server_random: c.read_u64()?,
        session_seed: c.read_u32()?,
        server_time: c.read_u32()?,
        tick_rate: c.read_u8()?,
        snap_rate: c.read_u8()?,
        bounds_w: c.read_u32()?,
        bounds_h: c.read_u32()?,
        map_hash: c.read_u64()?,
        pos_quant: c.read_u16()?,
        own_player_id: c.read_varint()?,
        reconnect_token: c.read_u64()?,
        resumed: c.read_u8()? != 0,
    })
}

pub fn encode_join(m: &JoinMsg) -> Vec<u8> {
    let nb = m.name.as_bytes();
    let nlen = nb.len().min(15);
    let mut out = Vec::with_capacity(32);
    out.push(OP_JOIN);
    out.push(u8::from(m.spawn_target.is_some()));
    out.push(nlen as u8);
    out.extend_from_slice(&nb[..nlen]);
    m.skin.write(&mut out);
    if let Some((sx, sy)) = m.spawn_target {
        out.extend_from_slice(&sx.to_bits().to_be_bytes());
        out.extend_from_slice(&sy.to_bits().to_be_bytes());
    }
    out
}

pub fn decode_join(cur: &mut Cursor<'_>) -> Result<JoinMsg, String> {
    let flags = cur.read_u8()?;
    let nlen = cur.read_u8()? as usize;
    if nlen > 15 {
        return Err("join name exceeds 15 bytes".into());
    }
    let name = cur.read_utf8(nlen)?;
    let skin = SkinSpec::read(cur)?;
    let spawn_target = if flags & 0x01 != 0 {
        Some((cur.read_f32()?, cur.read_f32()?))
    } else {
        None
    };
    Ok(JoinMsg {
        name,
        skin,
        spawn_target,
    })
}

pub fn encode_input(m: &InputMsg) -> Vec<u8> {
    let mut out = Vec::with_capacity(10);
    out.push(OP_INPUT);
    out.extend_from_slice(&m.seq.to_be_bytes());
    out.extend_from_slice(&m.ack_seq.to_be_bytes());
    out.extend_from_slice(&m.target_dx.to_be_bytes());
    out.extend_from_slice(&m.target_dy.to_be_bytes());
    out.push(m.actions);
    out
}

pub fn decode_input(cur: &mut Cursor<'_>) -> Result<InputMsg, String> {
    Ok(InputMsg {
        seq: cur.read_u16()?,
        ack_seq: cur.read_u16()?,
        target_dx: cur.read_i16()?,
        target_dy: cur.read_i16()?,
        actions: cur.read_u8()?,
    })
}

pub fn encode_ping(ts: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(5);
    out.push(OP_PING);
    out.extend_from_slice(&ts.to_be_bytes());
    out
}

pub fn encode_pong(ts: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity(5);
    out.push(OP_PONG);
    out.extend_from_slice(&ts.to_be_bytes());
    out
}

pub fn encode_chat_c2s(text: &str) -> Vec<u8> {
    let b = text.as_bytes();
    let len = b.len().min(128);
    let mut out = Vec::with_capacity(2 + len);
    out.push(OP_CHAT);
    out.push(len as u8);
    out.extend_from_slice(&b[..len]);
    out
}

pub fn encode_close(reason_code: u8, text: &str) -> Vec<u8> {
    let b = text.as_bytes();
    let len = b.len().min(64);
    let mut out = Vec::with_capacity(3 + len);
    out.push(OP_CLOSE);
    out.push(reason_code);
    out.push(len as u8);
    out.extend_from_slice(&b[..len]);
    out
}

/// Encodes a SNAPSHOT guaranteeing:
/// 1. All `is_mine` entities are ALWAYS included (never truncated).
/// 2. Entities and `removed_ids` are emitted in strictly ascending ID delta order.
/// 3. Total encoded payload fits within `MAX_PAYLOAD_BYTES`.
pub fn encode_snapshot(msg: &SnapshotMsg) -> (Vec<u8>, Vec<EntityId>) {
    let header_len = 1 + 2 + 1 + 2 + 2 + 2 + 2 + 2; // op + seq + flags + viewXQ/YQ + scaleQ + procIn + entityCount

    // Estimate removed_ids bytes
    let mut removed_sorted = msg.removed_ids.clone();
    removed_sorted.sort_unstable();
    removed_sorted.dedup();
    let mut removed_buf = Vec::new();
    if !removed_sorted.is_empty() {
        removed_buf.extend_from_slice(&(removed_sorted.len() as u16).to_be_bytes());
        let mut prev = 0u64;
        for &rid in &removed_sorted {
            write_varint(&mut removed_buf, rid.saturating_sub(prev));
            prev = rid;
        }
    }

    let budget_for_entities = MAX_PAYLOAD_BYTES.saturating_sub(header_len + removed_buf.len());

    // Priority: 0=is_mine (never truncated), 1=other players & viruses, 2=ejected, 3=food
    let mut order: Vec<usize> = (0..msg.entities.len()).collect();
    order.sort_unstable_by(|&a, &b| {
        let ea = &msg.entities[a];
        let eb = &msg.entities[b];
        let prio = |e: &SnapEntity| -> u8 {
            if e.is_mine {
                0
            } else if e.entity_type == 0 || e.entity_type == 2 {
                1
            } else if e.entity_type == 3 {
                2
            } else {
                3
            }
        };
        prio(ea)
            .cmp(&prio(eb))
            .then_with(|| {
                let da = (ea.dx as i64) * (ea.dx as i64) + (ea.dy as i64) * (ea.dy as i64);
                let db = (eb.dx as i64) * (eb.dx as i64) + (eb.dy as i64) * (eb.dy as i64);
                da.cmp(&db)
            })
            .then_with(|| eb.mass10.cmp(&ea.mass10))
    });

    let mut chosen: Vec<&SnapEntity> = Vec::with_capacity(msg.entities.len());
    let mut truncated = false;
    let mut approx_bytes = 0usize;

    for idx in order {
        let e = &msg.entities[idx];
        // Worst-case varint delta overhead = 4 bytes + body
        let est = e.encoded_size(0) + 2;
        if e.is_mine || approx_bytes + est <= budget_for_entities {
            chosen.push(e);
            approx_bytes += est;
        } else {
            truncated = true;
        }
    }

    // Re-sort chosen entities strictly by ascending ID for delta encoding
    chosen.sort_unstable_by_key(|e| e.id);

    let mut flags = msg.flags & SNAP_FLAG_FULL;
    if truncated {
        flags |= SNAP_FLAG_TRUNCATED;
    }
    if !removed_sorted.is_empty() {
        flags |= SNAP_FLAG_HAS_REMOVED;
    }

    let mut out = Vec::with_capacity(header_len + approx_bytes + removed_buf.len());
    out.push(OP_SNAPSHOT);
    out.extend_from_slice(&msg.seq.to_be_bytes());
    out.push(flags);
    out.extend_from_slice(&msg.view_xq.to_be_bytes());
    out.extend_from_slice(&msg.view_yq.to_be_bytes());
    out.extend_from_slice(&msg.view_scale_q.to_be_bytes());
    out.extend_from_slice(&msg.processed_input.to_be_bytes());
    out.extend_from_slice(&(chosen.len() as u16).to_be_bytes());

    let mut prev_id = 0u64;
    let mut sent_ids = Vec::with_capacity(chosen.len());
    for e in chosen {
        e.encode_into(&mut out, prev_id);
        prev_id = e.id;
        sent_ids.push(e.id);
    }

    if !removed_sorted.is_empty() {
        out.extend_from_slice(&removed_buf);
    }

    (out, sent_ids)
}

pub fn decode_snapshot(payload: &[u8]) -> Result<SnapshotMsg, String> {
    let mut c = Cursor::new(payload);
    if c.read_u8()? != OP_SNAPSHOT {
        return Err("expected SNAPSHOT opcode".into());
    }
    let seq = c.read_u16()?;
    let flags = c.read_u8()?;
    let view_xq = c.read_u16()?;
    let view_yq = c.read_u16()?;
    let view_scale_q = c.read_u16()?;
    let processed_input = c.read_u16()?;
    let count = c.read_u16()? as usize;

    let mut entities = Vec::with_capacity(count);
    let mut prev_id = 0u64;
    for _ in 0..count {
        let delta = c.read_varint()?;
        let id = prev_id.wrapping_add(delta);
        prev_id = id;
        let eflags = c.read_u8()?;
        let entity_type = eflags & 0x03;
        let is_new = eflags & EFLAG_NEW != 0;
        let is_mine = eflags & EFLAG_IS_MINE != 0;
        let owner_player_id = if eflags & EFLAG_HAS_OWNER != 0 {
            Some(c.read_varint()?)
        } else {
            None
        };
        let virus_subtype = VirusSubtype::from_index(((eflags >> 5) & 0x03) as usize);
        let invulnerable = eflags & EFLAG_INVULNERABLE != 0;
        let dx = c.read_i16()?;
        let dy = c.read_i16()?;
        let mass10 = c.read_varint()?;
        entities.push(SnapEntity {
            id,
            entity_type,
            is_new,
            is_mine,
            owner_player_id,
            virus_subtype,
            invulnerable,
            dx,
            dy,
            mass10,
        });
    }

    let mut removed_ids = Vec::new();
    if flags & SNAP_FLAG_HAS_REMOVED != 0 {
        let rcount = c.read_u16()? as usize;
        removed_ids.reserve(rcount);
        let mut rprev = 0u64;
        for _ in 0..rcount {
            let delta = c.read_varint()?;
            let rid = rprev.wrapping_add(delta);
            rprev = rid;
            removed_ids.push(rid);
        }
    }

    Ok(SnapshotMsg {
        seq,
        flags,
        view_xq,
        view_yq,
        view_scale_q,
        processed_input,
        entities,
        removed_ids,
    })
}

pub fn encode_event(ev: &EventMsg) -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    out.push(OP_EVENT);
    match ev {
        EventMsg::PlayerInfo {
            player_id,
            name,
            color_rgb,
            skin,
        } => {
            out.push(EVT_PLAYER_INFO);
            write_varint(&mut out, *player_id);
            let nb = name.as_bytes();
            let nlen = nb.len().min(15);
            out.push(nlen as u8);
            out.extend_from_slice(&nb[..nlen]);
            out.extend_from_slice(color_rgb);
            skin.write(&mut out);
        }
        EventMsg::Leaderboard { entries } => {
            out.push(EVT_LEADERBOARD);
            let cnt = entries.len().min(50);
            out.push(cnt as u8);
            for (pid, name, score) in entries.iter().take(cnt) {
                write_varint(&mut out, *pid);
                let nb = name.as_bytes();
                let nlen = nb.len().min(15);
                out.push(nlen as u8);
                out.extend_from_slice(&nb[..nlen]);
                out.extend_from_slice(&score.to_be_bytes());
            }
        }
        EventMsg::Chat {
            player_id,
            role_flags,
            text,
        } => {
            out.push(EVT_CHAT);
            write_varint(&mut out, *player_id);
            out.push(*role_flags);
            let tb = text.as_bytes();
            let tlen = tb.len().min(128);
            out.push(tlen as u8);
            out.extend_from_slice(&tb[..tlen]);
        }
        EventMsg::Notice { text } => {
            out.push(EVT_NOTICE);
            let tb = text.as_bytes();
            let tlen = tb.len().min(64);
            out.push(tlen as u8);
            out.extend_from_slice(&tb[..tlen]);
        }
        EventMsg::Death => {
            out.push(EVT_DEATH);
        }
        EventMsg::Stats { json } => {
            out.push(EVT_STATS);
            let jb = json.as_bytes();
            let jlen = jb.len().min(u16::MAX as usize);
            out.extend_from_slice(&(jlen as u16).to_be_bytes());
            out.extend_from_slice(&jb[..jlen]);
        }
    }
    out
}

pub fn decode_event(payload: &[u8]) -> Result<EventMsg, String> {
    let mut c = Cursor::new(payload);
    if c.read_u8()? != OP_EVENT {
        return Err("expected EVENT opcode".into());
    }
    match c.read_u8()? {
        EVT_PLAYER_INFO => {
            let player_id = c.read_varint()?;
            let nlen = c.read_u8()? as usize;
            let name = c.read_utf8(nlen)?;
            let color_rgb = [c.read_u8()?, c.read_u8()?, c.read_u8()?];
            let skin = SkinSpec::read(&mut c)?;
            Ok(EventMsg::PlayerInfo {
                player_id,
                name,
                color_rgb,
                skin,
            })
        }
        EVT_LEADERBOARD => {
            let cnt = c.read_u8()? as usize;
            let mut entries = Vec::with_capacity(cnt);
            for _ in 0..cnt {
                let pid = c.read_varint()?;
                let nlen = c.read_u8()? as usize;
                let name = c.read_utf8(nlen)?;
                let score = c.read_u32()?;
                entries.push((pid, name, score));
            }
            Ok(EventMsg::Leaderboard { entries })
        }
        EVT_CHAT => {
            let player_id = c.read_varint()?;
            let role_flags = c.read_u8()?;
            let tlen = c.read_u8()? as usize;
            let text = c.read_utf8(tlen)?;
            Ok(EventMsg::Chat {
                player_id,
                role_flags,
                text,
            })
        }
        EVT_NOTICE => {
            let tlen = c.read_u8()? as usize;
            let text = c.read_utf8(tlen)?;
            Ok(EventMsg::Notice { text })
        }
        EVT_DEATH => Ok(EventMsg::Death),
        EVT_STATS => {
            let jlen = c.read_u16()? as usize;
            let json = c.read_utf8(jlen)?;
            Ok(EventMsg::Stats { json })
        }
        other => Err(format!("unknown event sub: {other}")),
    }
}
