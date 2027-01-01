// AGAR2 CLIENT-WIRE v2.0 protocol module for gameWorker.js
// Interface matches protocolOgar/protocolV4:
//   init/onOpen/parseMessage/sendMouseMove/sendPlay/sendChat/
//   handleKeyDown/handleKeyUp/spectate/ping/resetKeysState/clearPing/setNetConfig

var protocolAgar2 = (function () {
    const PROTO_VERSION = 2;
    const BUCKETS = [32, 64, 128, 256, 512, 1024, 2048];
    const MAX_PAYLOAD_BYTES = 16384 - 3;

    const OP_HELLO = 0x00;
    const OP_JOIN = 0x01;
    const OP_SPECTATE = 0x02;
    const OP_INPUT = 0x03;
    const OP_PING = 0x04;
    const OP_CHAT = 0x05;

    const OP_WELCOME = 0x10;
    const OP_SNAPSHOT = 0x11;
    const OP_EVENT = 0x12;
    const OP_PONG = 0x13;
    const OP_CLOSE = 0x14;

    const EVT_PLAYER_INFO = 0;
    const EVT_LEADERBOARD = 1;
    const EVT_CHAT = 2;
    const EVT_NOTICE = 3;
    const EVT_DEATH = 4;
    const EVT_STATS = 5;

    const KEY_MAP = {
        32: { prop: "space", actionBit: 0x01, repeat: false },
        87: { prop: "w",     actionBit: 0x02, repeat: true  },
    };

    // Pure synchronous FIPS 180-4 SHA-256 (returns Uint8Array(32))
    const SHA_K = new Uint32Array([
        0x428a2f98,0x71374491,0xb5c0fbcf,0xe9b5dba5,0x3956c25b,0x59f111f1,0x923f82a4,0xab1c5ed5,
        0xd807aa98,0x12835b01,0x243185be,0x550c7dc3,0x72be5d74,0x80deb1fe,0x9bdc06a7,0xc19bf174,
        0xe49b69c1,0xefbe4786,0x0fc19dc6,0x240ca1cc,0x2de92c6f,0x4a7484aa,0x5cb0a9dc,0x76f988da,
        0x983e5152,0xa831c66d,0xb00327c8,0xbf597fc7,0xc6e00bf3,0xd5a79147,0x06ca6351,0x14292967,
        0x27b70a85,0x2e1b2138,0x4d2c6dfc,0x53380d13,0x650a7354,0x766a0abb,0x81c2c92e,0x92722c85,
        0xa2bfe8a1,0xa81a664b,0xc24b8b70,0xc76c51a3,0xd192e819,0xd6990624,0xf40e3585,0x106aa070,
        0x19a4c116,0x1e376c08,0x2748774c,0x34b0bcb5,0x391c0cb3,0x4ed8aa4a,0x5b9cca4f,0x682e6ff3,
        0x748f82ee,0x78a5636f,0x84c87814,0x8cc70208,0x90befffa,0xa4506ceb,0xbef9a3f7,0xc67178f2
    ]);
    const _shaMsg64 = new Uint8Array(64);
    const _shaMsg64DV = new DataView(_shaMsg64.buffer);
    const _shaW = new Uint32Array(64);
    const _shaOut = new Uint8Array(32);
    const _shaOutDV = new DataView(_shaOut.buffer);
    const _ksIn = new Uint8Array(38);
    const _ksInDV = new DataView(_ksIn.buffer);
    const _textEncoder = new TextEncoder();
    const _textDecoder = new TextDecoder();

    function rotr(x, n) { return (x >>> n) | (x << (32 - n)); }
    function sha256(bytes, outBuf) {
        const len = bytes.length;
        const bitLen = len * 8;
        let msg, dv, paddedLen;
        if (len <= 55) {
            _shaMsg64.fill(0);
            _shaMsg64.set(bytes);
            _shaMsg64[len] = 0x80;
            _shaMsg64DV.setUint32(56, Math.floor(bitLen / 0x100000000), false);
            _shaMsg64DV.setUint32(60, bitLen >>> 0, false);
            msg = _shaMsg64;
            dv = _shaMsg64DV;
            paddedLen = 64;
        } else {
            paddedLen = Math.ceil((len + 9) / 64) * 64;
            msg = new Uint8Array(paddedLen);
            msg.set(bytes);
            msg[len] = 0x80;
            dv = new DataView(msg.buffer);
            dv.setUint32(paddedLen - 8, Math.floor(bitLen / 0x100000000), false);
            dv.setUint32(paddedLen - 4, bitLen >>> 0, false);
        }

        let h0 = 0x6a09e667, h1 = 0xbb67ae85, h2 = 0x3c6ef372, h3 = 0xa54ff53a;
        let h4 = 0x510e527f, h5 = 0x9b05688c, h6 = 0x1f83d9ab, h7 = 0x5be0cd19;
        const w = _shaW;
        for (let off = 0; off < paddedLen; off += 64) {
            for (let i = 0; i < 16; i++) w[i] = dv.getUint32(off + i * 4, false);
            for (let i = 16; i < 64; i++) {
                const s0 = rotr(w[i - 15], 7) ^ rotr(w[i - 15], 18) ^ (w[i - 15] >>> 3);
                const s1 = rotr(w[i - 2], 17) ^ rotr(w[i - 2], 19) ^ (w[i - 2] >>> 10);
                w[i] = (w[i - 16] + s0 + w[i - 7] + s1) >>> 0;
            }
            let a = h0, b = h1, c = h2, d = h3, e = h4, f = h5, g = h6, hh = h7;
            for (let i = 0; i < 64; i++) {
                const s1 = rotr(e, 6) ^ rotr(e, 11) ^ rotr(e, 25);
                const ch = (e & f) ^ ((~e) & g);
                const t1 = (hh + s1 + ch + SHA_K[i] + w[i]) >>> 0;
                const s0 = rotr(a, 2) ^ rotr(a, 13) ^ rotr(a, 22);
                const maj = (a & b) ^ (a & c) ^ (b & c);
                const t2 = (s0 + maj) >>> 0;
                hh = g; g = f; f = e; e = (d + t1) >>> 0;
                d = c; c = b; b = a; a = (t1 + t2) >>> 0;
            }
            h0 = (h0 + a) >>> 0; h1 = (h1 + b) >>> 0; h2 = (h2 + c) >>> 0; h3 = (h3 + d) >>> 0;
            h4 = (h4 + e) >>> 0; h5 = (h5 + f) >>> 0; h6 = (h6 + g) >>> 0; h7 = (h7 + hh) >>> 0;
        }
        const odv = outBuf ? new DataView(outBuf.buffer, outBuf.byteOffset, 32) : _shaOutDV;
        odv.setUint32(0, h0, false); odv.setUint32(4, h1, false); odv.setUint32(8, h2, false); odv.setUint32(12, h3, false);
        odv.setUint32(16, h4, false); odv.setUint32(20, h5, false); odv.setUint32(24, h6, false); odv.setUint32(28, h7, false);
        return outBuf || _shaOut;
    }

    function writeVarint(arr, v) {
        let x = BigInt(v);
        while (true) {
            let b = Number(x & 0x7Fn);
            x >>= 7n;
            if (x !== 0n) b |= 0x80;
            arr.push(b);
            if (x === 0n) break;
        }
    }
    function readVarint(dv, state) {
        let res = 0n, shift = 0n;
        while (true) {
            const b = dv.getUint8(state.o++);
            res |= BigInt(b & 0x7F) << shift;
            if ((b & 0x80) === 0) return Number(res);
            shift += 7n;
        }
    }
    function utf8Encode(str) {
        return _textEncoder.encode(str || "");
    }
    function utf8Decode(dv, off, len) {
        return _textDecoder.decode(new Uint8Array(dv.buffer, dv.byteOffset + off, len));
    }

    let ctx = null;
    let netMagic = 0x5AF3C0DE;
    let debugIdentity = false;
    let sessionKey = null;
    let encodeOp = new Uint8Array(256);
    let decodeOp = new Uint8Array(256);
    let hasCipher = false;

    let clientRandomHi = 0, clientRandomLo = 0;
    let outSeq = 1;
    let inputSeq = 1;
    let lastAckSeq = 0;
    let pendingActions = 0;
    let posQuant = 4;
    let viewCenterX = 0, viewCenterY = 0;
    let ownPlayerId = 0;
    let reconnectToken = new Uint8Array(8);
    let pingLoopId = null;
    let pingSentAt = 0;
    let playerInfo = new Map();
    let entityOwners = new Map();
    let lastMouseX = 0, lastMouseY = 0, hasLastMouse = false;
    let lastInputSentAt = 0;
    let pendingPlay = null;
    const FOOD_PALETTE = [
        "#ff5555", "#ff9933", "#ffdd33", "#66ee55",
        "#33ddaa", "#33bbff", "#5577ff", "#aa55ff",
        "#ff55cc", "#ff7799", "#99ff33", "#33ffee"
    ];

    function setNetConfig(cfg) {
        if (!cfg) return;
        if (typeof cfg.netMagic === "string") {
            const parsed = parseInt(cfg.netMagic.replace(/^0x/i, ""), 16);
            if (!Number.isNaN(parsed)) netMagic = parsed >>> 0;
        } else if (typeof cfg.netMagic === "number") {
            netMagic = cfg.netMagic >>> 0;
        }
        if (typeof cfg.debug === "boolean") debugIdentity = cfg.debug;
    }

    function init(_ctx) { ctx = _ctx; }

    function deriveCipher(sRandBytes, sessionSeed) {
        const mat = new Uint8Array(20);
        const dv = new DataView(mat.buffer);
        dv.setUint32(0, clientRandomHi, false);
        dv.setUint32(4, clientRandomLo, false);
        mat.set(sRandBytes, 8);
        dv.setUint32(16, sessionSeed >>> 0, false);
        sessionKey = sha256(mat, new Uint8Array(32));

        for (let i = 0; i < 256; i++) encodeOp[i] = i;
        if (!debugIdentity) {
            const shufIn = new Uint8Array(39);
            shufIn.set(sessionKey, 0);
            shufIn.set(utf8Encode("shuffle"), 32);
            const shuffleSeed = sha256(shufIn, new Uint8Array(32));

            let counter = 0;
            let block = null;
            let blockPos = 32;
            const nextU32 = function () {
                if (blockPos + 4 > 32) {
                    const bIn = new Uint8Array(36);
                    bIn.set(shuffleSeed, 0);
                    new DataView(bIn.buffer).setUint32(32, counter >>> 0, false);
                    block = sha256(bIn);
                    counter = (counter + 1) >>> 0;
                    blockPos = 0;
                }
                const v = new DataView(block.buffer).getUint32(blockPos, false);
                blockPos += 4;
                return v;
            };
            for (let i = 255; i >= 1; i--) {
                const j = nextU32() % (i + 1);
                const tmp = encodeOp[i];
                encodeOp[i] = encodeOp[j];
                encodeOp[j] = tmp;
            }
        }
        for (let c = 0; c < 256; c++) decodeOp[encodeOp[c]] = c;
        hasCipher = true;
    }

    function applyKeystream(seq, payload) {
        if (debugIdentity || !sessionKey) return;
        _ksIn.set(sessionKey, 0);
        _ksInDV.setUint16(32, seq & 0xFFFF, false);
        let chunkIdx = 0;
        let pos = 0;
        while (pos < payload.length) {
            _ksInDV.setUint32(34, chunkIdx >>> 0, false);
            const ks = sha256(_ksIn);
            const end = Math.min(pos + 32, payload.length);
            for (let i = pos; i < end; i++) payload[i] ^= ks[i - pos];
            pos = end;
            chunkIdx = (chunkIdx + 1) >>> 0;
        }
    }

    function sendEncrypted(plain) {
        if (!hasCipher || plain.length === 0 || plain.length > MAX_PAYLOAD_BYTES) return;
        let targetLen = plain.length;
        for (let i = 0; i < BUCKETS.length; i++) {
            if (BUCKETS[i] >= plain.length) { targetLen = BUCKETS[i]; break; }
        }
        const pay = new Uint8Array(targetLen);
        pay.set(plain);
        pay[0] = encodeOp[pay[0]];
        const seq = outSeq & 0xFFFF;
        outSeq = (outSeq + 1) & 0xFFFF;
        applyKeystream(seq, pay);
        const frame = new Uint8Array(3 + pay.length);
        frame[0] = 0x01;
        frame[1] = (seq >>> 8) & 0xFF;
        frame[2] = seq & 0xFF;
        frame.set(pay, 3);
        ctx.wsSend(frame);
    }

    function onOpen() {
        hasCipher = false;
        outSeq = 1;
        inputSeq = 1;
        lastAckSeq = 0;
        pendingActions = 0;
        playerInfo.clear();
        entityOwners.clear();
        hasLastMouse = false;

        const rBuf = new Uint8Array(8);
        (self.crypto || crypto).getRandomValues(rBuf);
        const rdv = new DataView(rBuf.buffer);
        clientRandomHi = rdv.getUint32(0, false);
        clientRandomLo = rdv.getUint32(4, false);

        const pIn = new Uint8Array(12);
        const pdv = new DataView(pIn.buffer);
        pdv.setUint32(0, clientRandomHi, false);
        pdv.setUint32(4, clientRandomLo, false);
        pdv.setUint32(8, netMagic >>> 0, false);
        const proofHash = sha256(pIn);
        const proof = new DataView(proofHash.buffer).getUint32(0, false);

        const hello = new Uint8Array(3 + 22);
        const hdv = new DataView(hello.buffer);
        hello[0] = 0; // plaintext
        hdv.setUint16(1, 0, false);
        hello[3] = OP_HELLO;
        hello[4] = PROTO_VERSION;
        hdv.setUint32(5, clientRandomHi, false);
        hdv.setUint32(9, clientRandomLo, false);
        hdv.setUint32(13, proof, false);
        hello.set(reconnectToken, 17);
        ctx.wsSend(hello);
    }

    function parseMessage(evt) {
        const raw = new Uint8Array(evt.data);
        if (raw.length < 3) return;
        const flags = raw[0];
        const seq = ((raw[1] << 8) | raw[2]) & 0xFFFF;
        const payload = raw.slice(3);
        if ((flags & 0x01) !== 0) {
            if (!hasCipher) return;
            applyKeystream(seq, payload);
            payload[0] = decodeOp[payload[0]];
        }
        const dv = new DataView(payload.buffer, payload.byteOffset, payload.byteLength);
        const st = { o: 0 };
        const op = dv.getUint8(st.o++);
        const cells = ctx.cells, leaderboard = ctx.leaderboard, border = ctx.border,
              target = ctx.target, stats = ctx.stats, chat = ctx.chat;

        switch (op) {
            case OP_WELCOME: {
                const sRand = payload.slice(st.o, st.o + 8); st.o += 8;
                const sessionSeed = dv.getUint32(st.o, false); st.o += 4;
                st.o += 4; // serverTime
                st.o += 2; // tickRate, snapRate
                const bw = dv.getUint32(st.o, false); st.o += 4;
                const bh = dv.getUint32(st.o, false); st.o += 4;
                st.o += 8; // mapHash
                posQuant = dv.getUint16(st.o, false) || 4; st.o += 2;
                ownPlayerId = readVarint(dv, st);
                reconnectToken = payload.slice(st.o, st.o + 8); st.o += 8;

                deriveCipher(sRand, sessionSeed);
                border.left = 0; border.top = 0; border.right = bw; border.bottom = bh;
                border.width = bw; border.height = bh;
                border.centerX = bw / 2; border.centerY = bh / 2;
                if (!ctx.mapCenterSet()) ctx.setMapCenter(border.centerX, border.centerY);
                ctx.onConnected();
                if (pendingPlay) {
                    const pp = pendingPlay;
                    pendingPlay = null;
                    sendPlay(pp.name, pp.spawnTarget);
                }
                clearPing();
                pingLoopId = setInterval(() => {
                    pingSentAt = Date.now();
                    ping();
                    if (hasCipher && Date.now() - lastInputSentAt >= 900) {
                        sendMouseMove(hasLastMouse ? lastMouseX : viewCenterX, hasLastMouse ? lastMouseY : viewCenterY);
                    }
                }, 1000);
                break;
            }
            case OP_SNAPSHOT: {
                const syncUpdStamp = ctx.syncUpdStamp();
                const snapSeq = dv.getUint16(st.o, false); st.o += 2;
                const sFlags = dv.getUint8(st.o++);
                const vxq = dv.getUint16(st.o, false); st.o += 2;
                const vyq = dv.getUint16(st.o, false); st.o += 2;
                const vScaleQ = dv.getUint16(st.o, false); st.o += 2;
                st.o += 2; // processedInput
                const count = dv.getUint16(st.o, false); st.o += 2;

                lastAckSeq = snapSeq;
                viewCenterX = vxq * posQuant;
                viewCenterY = vyq * posQuant;
                if (cells.mine.length === 0) {
                    target.x = viewCenterX;
                    target.y = viewCenterY;
                }
                if (ctx.autoZoomEnabled()) target.z = vScaleQ / 10000.0;

                const isFull = (sFlags & 0x01) !== 0;
                const seenFull = isFull ? new Set() : null;
                let prevId = 0;
                for (let i = 0; i < count; i++) {
                    const id = prevId + readVarint(dv, st);
                    prevId = id;
                    if (seenFull) seenFull.add(id);
                    const eflags = dv.getUint8(st.o++);
                    const etype = eflags & 0x03;
                    const isMine = (eflags & 0x08) !== 0;
                    let owner = entityOwners.get(id);
                    if ((eflags & 0x10) !== 0) {
                        owner = readVarint(dv, st);
                        entityOwners.set(id, owner);
                    }
                    const vSub = (eflags >> 5) & 0x03;
                    const dx = dv.getInt16(st.o, false); st.o += 2;
                    const dy = dv.getInt16(st.o, false); st.o += 2;
                    const mass10 = readVarint(dv, st);
                    const x = viewCenterX + dx * posQuant;
                    const y = viewCenterY + dy * posQuant;
                    const s = Math.sqrt((mass10 / 10.0) * 100.0);

                    let color = "#ffaa33";
                    let name = null;
                    let skin = null;
                    let cellFlags = 0;
                    if (etype === 1) { cellFlags = 0x80; color = FOOD_PALETTE[id % FOOD_PALETTE.length]; }
                    else if (etype === 2) {
                        cellFlags = 0x01;
                        color = vSub === 1 ? "#3399ff" : (vSub === 2 ? "#cc44ff" : "#33ff33");
                    } else if (etype === 3) { cellFlags = 0x20; color = FOOD_PALETTE[id % FOOD_PALETTE.length]; }
                    else if (etype === 0 && owner != null) {
                        const info = playerInfo.get(owner);
                        if (info) {
                            color = info.color;
                            name = info.name;
                            skin = info.skin;
                        }
                    }

                    let cell = cells.byId.get(id);
                    if (cell) {
                        cell.update(syncUpdStamp);
                        cell.updated = syncUpdStamp;
                        cell.ox = cell.x; cell.oy = cell.y; cell.os = cell.s;
                        cell.nx = x; cell.ny = y; cell.ns = s;
                        if (etype === 0 && name != null && cell.name !== name) cell.setName(name);
                        if (etype === 0 && skin && cell.skin !== skin) cell.setSkin(skin);
                        if (etype === 0 && cell.color !== color) cell.setColor(color);
                    } else {
                        cell = new Cell(id, x, y, s, name, color, skin, cellFlags);
                        cells.byId.set(id, cell);
                        cells.list.push(cell);
                    }
                    if (isMine && !cells.mine.includes(id)) cells.mine.push(id);
                }

                if ((sFlags & 0x04) !== 0) {
                    const rCount = dv.getUint16(st.o, false); st.o += 2;
                    let rPrev = 0;
                    for (let i = 0; i < rCount; i++) {
                        const rid = rPrev + readVarint(dv, st);
                        rPrev = rid;
                        const c = cells.byId.get(rid);
                        if (c && !c.destroyed) c.destroy(null);
                        entityOwners.delete(rid);
                    }
                }
                if (seenFull) {
                    for (const [eid, c] of cells.byId.entries()) {
                        if (!seenFull.has(eid) && !c.destroyed) {
                            c.destroy(null);
                            entityOwners.delete(eid);
                        }
                    }
                }
                break;
            }
            case OP_EVENT: {
                const sub = dv.getUint8(st.o++);
                if (sub === EVT_PLAYER_INFO) {
                    const pid = readVarint(dv, st);
                    const nlen = dv.getUint8(st.o++);
                    const name = utf8Decode(dv, st.o, nlen); st.o += nlen;
                    const r = dv.getUint8(st.o++), g = dv.getUint8(st.o++), b = dv.getUint8(st.o++);
                    const sType = dv.getUint8(st.o++);
                    let skin = null;
                    if (sType === 1) { st.o += 2; }
                    else if (sType === 2) {
                        const slen = dv.getUint16(st.o, false); st.o += 2;
                        skin = utf8Decode(dv, st.o, slen); st.o += slen;
                    }
                    const color = bytesToColor(r, g, b);
                    playerInfo.set(pid, { name, color, skin });
                    for (const [eid, owner] of entityOwners.entries()) {
                        if (owner === pid) {
                            const ec = cells.byId.get(eid);
                            if (ec) {
                                ec.setName(name);
                                ec.setColor(color);
                                if (skin) ec.setSkin(skin);
                            }
                        }
                    }
                } else if (sub === EVT_LEADERBOARD) {
                    const cnt = dv.getUint8(st.o++);
                    leaderboard.type = "ffa";
                    leaderboard.items = [];
                    for (let i = 0; i < cnt; i++) {
                        const pid = readVarint(dv, st);
                        const nlen = dv.getUint8(st.o++);
                        const name = utf8Decode(dv, st.o, nlen) || "未命名細胞"; st.o += nlen;
                        st.o += 4; // score
                        leaderboard.items.push({ me: pid === ownPlayerId, name });
                    }
                    ctx.drawLeaderboard();
                } else if (sub === EVT_CHAT) {
                    const pid = readVarint(dv, st);
                    const roleFlags = dv.getUint8(st.o++);
                    const tlen = dv.getUint8(st.o++);
                    const message = utf8Decode(dv, st.o, tlen); st.o += tlen;
                    const info = playerInfo.get(pid);
                    const name = (roleFlags & 0x80) ? "[伺服器]" : (info && info.name ? info.name : "未命名細胞");
                    const color = (info && info.color) ? info.color : "#9B9B9B";
                    chat.messages.push({
                        name, color, message,
                        time: Date.now(), server: !!(roleFlags & 0x80),
                        admin: !!(roleFlags & 0x40), mod: !!(roleFlags & 0x20)
                    });
                    chat.waitUntil = Date.now() + Math.max(3000, 1000 + message.length * 150);
                    ctx.drawChat();
                } else if (sub === EVT_DEATH) {
                    cells.mine = [];
                    self.postMessage({ cmd: "dead" });
                } else if (sub === EVT_STATS) {
                    const jlen = dv.getUint16(st.o, false); st.o += 2;
                    try {
                        stats.info = JSON.parse(utf8Decode(dv, st.o, jlen));
                        ctx.drawStats();
                    } catch (e) {}
                }
                break;
            }
            case OP_PONG: {
                if (pingSentAt > 0) stats.latency = Math.max(0, Date.now() - pingSentAt);
                break;
            }
            case OP_CLOSE: {
                ctx.cleanupSocket();
                break;
            }
        }
    }

    function sendMouseMove(x, y) {
        if (!hasCipher) return;
        lastMouseX = x;
        lastMouseY = y;
        hasLastMouse = true;
        lastInputSentAt = Date.now();
        const dx = Math.max(-32768, Math.min(32767, Math.round((x - viewCenterX) / posQuant)));
        const dy = Math.max(-32768, Math.min(32767, Math.round((y - viewCenterY) / posQuant)));
        const seq = inputSeq & 0xFFFF;
        inputSeq = (inputSeq + 1) & 0xFFFF;
        const out = new Uint8Array(10);
        const dv = new DataView(out.buffer);
        out[0] = OP_INPUT;
        dv.setUint16(1, seq, false);
        dv.setUint16(3, lastAckSeq & 0xFFFF, false);
        dv.setInt16(5, dx, false);
        dv.setInt16(7, dy, false);
        out[9] = pendingActions;
        pendingActions = 0;
        sendEncrypted(out);
    }

    function sendPlay(name, spawnTarget) {
        if (!hasCipher) {
            pendingPlay = { name: name || "", spawnTarget: spawnTarget || null };
            return;
        }
        pendingPlay = null;
        let skin = null;
        let pureName = name || "";
        if (pureName.charAt(0) === "<") {
            const idx = pureName.indexOf(">");
            if (idx > 0) {
                skin = pureName.slice(1, idx);
                pureName = pureName.slice(idx + 1);
            }
        }
        const nb = utf8Encode(pureName).slice(0, 15);
        const hasSkin = !!(skin && skin.length > 0);
        const sb = hasSkin ? utf8Encode(skin).slice(0, 500) : new Uint8Array(0);
        const arr = [];
        arr.push(OP_JOIN);
        arr.push(spawnTarget ? 1 : 0);
        arr.push(nb.length);
        for (let i = 0; i < nb.length; i++) arr.push(nb[i]);
        if (hasSkin) {
            arr.push(2);
            arr.push((sb.length >>> 8) & 0xFF, sb.length & 0xFF);
            for (let i = 0; i < sb.length; i++) arr.push(sb[i]);
        } else {
            arr.push(0);
        }
        if (spawnTarget) {
            const f = new ArrayBuffer(8);
            const fdv = new DataView(f);
            fdv.setFloat32(0, spawnTarget.x, false);
            fdv.setFloat32(4, spawnTarget.y, false);
            const fb = new Uint8Array(f);
            for (let i = 0; i < 8; i++) arr.push(fb[i]);
        }
        sendEncrypted(new Uint8Array(arr));
    }

    function sendChat(text) {
        if (!hasCipher || !text) return;
        const tb = utf8Encode(text).slice(0, 128);
        const out = new Uint8Array(2 + tb.length);
        out[0] = OP_CHAT;
        out[1] = tb.length;
        out.set(tb, 2);
        sendEncrypted(out);
    }

    function handleKeyDown(keyCode) {
        const m = KEY_MAP[keyCode];
        if (!m) return;
        if (!m.repeat && ctx.pressedProp(m.prop)) return;
        pendingActions |= m.actionBit;
        sendMouseMove(hasLastMouse ? lastMouseX : viewCenterX, hasLastMouse ? lastMouseY : viewCenterY);
        ctx.setPressed(m.prop, 1);
    }

    function handleKeyUp(keyCode) {
        const m = KEY_MAP[keyCode];
        if (!m) return;
        ctx.setPressed(m.prop, 0);
    }

    function spectate() {
        if (!hasCipher) return;
        sendEncrypted(new Uint8Array([OP_SPECTATE, 0]));
    }

    function ping() {
        if (!hasCipher) return;
        const out = new Uint8Array(5);
        out[0] = OP_PING;
        new DataView(out.buffer).setUint32(1, Date.now() >>> 0, false);
        sendEncrypted(out);
    }

    function resetKeysState() {
        for (const k in KEY_MAP) ctx.setPressed(KEY_MAP[k].prop, 0);
        pendingActions = 0;
    }

    function clearPing() {
        if (pingLoopId) {
            clearInterval(pingLoopId);
            pingLoopId = null;
        }
    }

    return {
        engine: "agar2",
        KEY_MAP,
        setNetConfig,
        init,
        onOpen,
        parseMessage,
        sendMouseMove,
        sendPlay,
        sendChat,
        handleKeyDown,
        handleKeyUp,
        spectate,
        ping,
        resetKeysState,
        clearPing
    };
})();
