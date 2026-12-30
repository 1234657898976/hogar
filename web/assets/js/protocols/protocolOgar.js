// MultiOgar (新型) 協議模組
// 介面：init(ctx)、onOpen()、parseMessage(data)、sendMouseMove(x,y)、sendPlay(name, spawnTarget)、
//      sendChat(text)、handleKeyDown(keyCode)、handleKeyUp(keyCode)、spectate()、resetPing()、clearPing()
// 共享狀態由 ctx 注入後參考（ws、wsSend、cells、leaderboard、border、target、stats、camera、syncUpdStamp 等），
// 也直接讀主檔全域變數（因 importScripts 共用 scope，ctx 是入口方便但不影響可見性）

var protocolOgar = (function () {
    const UINT8_254 = new Uint8Array([254, 6, 0, 0, 0]);   // ver = 6
    const UINT8_255 = new Uint8Array([255, 1, 0, 0, 0]);   // key = 1
    const UINT8 = {
        1: new Uint8Array([1]),
        17: new Uint8Array([17]),
        18: new Uint8Array([18]),
        19: new Uint8Array([19]),
        21: new Uint8Array([21]),
        22: new Uint8Array([22]),
        23: new Uint8Array([23]),
        24: new Uint8Array([24]),
        25: new Uint8Array([25]),
        26: new Uint8Array([26]),
        27: new Uint8Array([27]),
        28: new Uint8Array([28]),
        29: new Uint8Array([29]),
        30: new Uint8Array([30]),
        31: new Uint8Array([31]),
        33: new Uint8Array([33]),
        34: new Uint8Array([34]),
        35: new Uint8Array([35]),
        36: new Uint8Array([36]),
        37: new Uint8Array([37]),
        38: new Uint8Array([38]),
        39: new Uint8Array([39]),
        40: new Uint8Array([40]),
        41: new Uint8Array([41]),
        42: new Uint8Array([42]),
        43: new Uint8Array([43]),
        254: new Uint8Array([254])
    };

    const KEY_MAP = {
        32: { prop: 'space', op: 17, repeat: false },
        87: { prop: 'w',     op: 21, repeat: true  },
        81: { prop: 'q',     op: 18, repeat: false, releaseOp: 19 },
        69: { prop: 'e',     op: 22, repeat: true  },
        82: { prop: 'r',     op: 23, repeat: true  },
        84: { prop: 't',     op: 24, repeat: false },
        80: { prop: 'p',     op: 25, repeat: false },
        79: { prop: 'o',     op: 26, repeat: false },
        77: { prop: 'm',     op: 27, repeat: false },
        73: { prop: 'i',     op: 28, repeat: false },
        89: { prop: 'y',     op: 30, repeat: true  },
        85: { prop: 'u',     op: 31, repeat: true  },
        75: { prop: 'k',     op: 29, repeat: false },
        76: { prop: 'l',     op: 33, repeat: false },
        72: { prop: 'h',     op: 34, repeat: false },
        90: { prop: 'z',     op: 35, repeat: true  },
        88: { prop: 'x',     op: 36, repeat: false },
        83: { prop: 's',     op: 37, repeat: true  },
        67: { prop: 'c',     op: 38, repeat: false },
        71: { prop: 'j',     op: 39, repeat: true  },
        74: { prop: 'g',     op: 40, repeat: true  },
        66: { prop: 'b',     op: 41, repeat: false },
        86: { prop: 'v',     op: 42, repeat: true  },
        78: { prop: 'n',     op: 43, repeat: true  }
    };

    let ctx = null;
    function init(_ctx) { ctx = _ctx; }

    function wsSend(data) { return ctx.wsSend(data); }

    function onOpen() {
        ctx.onConnected();
        wsSend(UINT8_254);
        wsSend(UINT8_255);
    }

    function parseMessage(data) {
        const syncUpdStamp = ctx.syncUpdStamp();
        let reader = new Reader(new DataView(data.data), 0, 1),
            packetId = reader.getUint8(),
            killer, killed, id, x, y, s, flags, cell, updColor, updName, updSkin,
            count, color, name, skin;
        const cells = ctx.cells, leaderboard = ctx.leaderboard, border = ctx.border,
              target = ctx.target, stats = ctx.stats, chat = ctx.chat;
        switch (packetId) {
            case 0x10:
                count = reader.getUint16();
                for (let i = 0; i < count; i++) {
                    killer = reader.getUint32();
                    killed = reader.getUint32();
                    let _cell = cells.byId.get(killed);
                    if (!cells.byId.has(killer) || !cells.byId.has(killed)) continue;
                    if (cells.mine.includes(killer) && syncUpdStamp - _cell.born > 100)
                        ctx.postSound(_cell.s < 20 ? "pellet" : "eat");
                    _cell.destroy(killer);
                }
                while (true) {
                    id = reader.getUint32();
                    if (id === 0) break;
                    x = reader.getInt32();
                    y = reader.getInt32();
                    s = reader.getUint16();
                    flags = reader.getUint8();
                    updColor = !!(flags & 0x02);
                    updName = !!(flags & 0x08);
                    updSkin = !!(flags & 0x04);
                    color = updColor ? bytesToColor(reader.getUint8(), reader.getUint8(), reader.getUint8()) : null;
                    skin = updSkin ? reader.getStringUTF8() : null;
                    name = updName ? reader.getStringUTF8() : null;
                    if (cells.byId.has(id)) {
                        cell = cells.byId.get(id);
                        cell.update(syncUpdStamp);
                        cell.updated = syncUpdStamp;
                        cell.ox = cell.x; cell.oy = cell.y; cell.os = cell.s;
                        cell.nx = x; cell.ny = y; cell.ns = s;
                        if (color) cell.setColor(color);
                        if (skin) cell.setSkin(skin);
                        if (name) cell.setName(name);
                    } else {
                        cell = new Cell(id, x, y, s, name, color, skin, flags);
                        cells.byId.set(id, cell);
                        cells.list.push(cell);
                    }
                }
                count = reader.getUint16();
                for (let i = 0; i < count; i++) {
                    killed = reader.getUint32();
                    if (cells.byId.has(killed) && !cells.byId.get(killed).destroyed) cells.byId.get(killed).destroy(null);
                }
                break;
            case 0x11:
                target.x = reader.getFloat32();
                target.y = reader.getFloat32();
                if (ctx.autoZoomEnabled()) {
                    target.z = reader.getFloat32();
                } else {
                    reader.getFloat32();
                }
                break;
            case 0x12:
                for (let cell of cells.byId.values()) cell.destroy(null);
                cells.mine = [];
                break;
            case 0x14:
                cells.mine = [];
                break;
            case 0x15:
                break;
            case 0x20:
                cells.mine.push(reader.getUint32());
                break;
            case 0x30:
                leaderboard.items = [];
                leaderboard.type = "text";
                count = reader.getUint32();
                for (let i = 0; i < count; ++i) leaderboard.items.push(reader.getStringUTF8());
                ctx.drawLeaderboard();
                break;
            case 0x31:
                leaderboard.items = [];
                leaderboard.type = "ffa";
                count = reader.getUint32();
                for (let i = 0; i < count; ++i) leaderboard.items.push({
                    me: !!reader.getUint32(),
                    name: reader.getStringUTF8() || "未命名細胞"
                });
                ctx.drawLeaderboard();
                break;
            case 0x32:
                leaderboard.items = [];
                leaderboard.type = "pie";
                count = reader.getUint32();
                for (let i = 0; i < count; ++i) leaderboard.items.push(reader.getFloat32());
                ctx.drawLeaderboard();
                break;
            case 0x40:
                border.left = reader.getFloat64();
                border.top = reader.getFloat64();
                border.right = reader.getFloat64();
                border.bottom = reader.getFloat64();
                border.width = border.right - border.left;
                border.height = border.bottom - border.top;
                border.centerX = (border.left + border.right) / 2;
                border.centerY = (border.top + border.bottom) / 2;
                if (data.data.byteLength === 33) break;
                if (!ctx.mapCenterSet()) {
                    ctx.setMapCenter(border.centerX, border.centerY);
                }
                reader.getUint32();
                if (!/MultiOgar/.test(reader.getStringUTF8()) || stats.pingLoopId) break;
                stats.pingLoopId = setInterval(() => {
                    wsSend(UINT8[254]);
                    stats.pingLoopStamp = Date.now();
                }, 2000);
                break;
            case 0x63:
                flags = reader.getUint8();
                color = bytesToColor(reader.getUint8(), reader.getUint8(), reader.getUint8());
                name = reader.getStringUTF8().trim();
                let reg = /\{([\w]+)\}/.exec(name);
                if (reg) name = name.replace(reg[0], "").trim();
                let message = reader.getStringUTF8();
                if (message.includes("MultiOgar") || message.includes("version")) return;
                let server = !!(flags & 0x80),
                    admin = !!(flags & 0x40),
                    mod = !!(flags & 0x20);
                if (server && name !== "伺服器") name = "[伺服器] " + name;
                if (admin) name = "[管理員] " + name;
                if (mod) name = "[MOD] " + name;
                let wait = Math.max(3000, 1000 + message.length * 150);
                chat.waitUntil = syncUpdStamp - chat.waitUntil > 1000 ? syncUpdStamp + wait : chat.waitUntil + wait;
                chat.messages.push({ server, admin, mod, color, name, message, time: syncUpdStamp });
                ctx.drawChat();
                break;
            case 0xFE:
                stats.info = JSON.parse(reader.getStringUTF8());
                stats.latency = syncUpdStamp - stats.pingLoopStamp;
                ctx.drawStats();
                break;
            default:
                ctx.cleanupSocket();
                break;
        }
    }

    function sendMouseMove(x, y) {
        let writer = new Writer(1);
        writer.setUint8(0x10);
        writer.setUint32(x);
        writer.setUint32(y);
        writer._b.push(0, 0, 0, 0);
        wsSend(writer);
    }

    function sendPlay(name, spawnTarget) {
        let writer = new Writer(1);
        writer.setUint8(0x00);
        writer.setStringUTF8(name);
        if (spawnTarget) {
            writer.setFloat32(spawnTarget.x);
            writer.setFloat32(spawnTarget.y);
        }
        wsSend(writer);
    }

    function sendChat(text) {
        let writer = new Writer();
        writer.setUint8(0x63);
        writer.setUint8(0);
        writer.setStringUTF8(text);
        wsSend(writer);
    }

    function handleKeyDown(keyCode) {
        let m = KEY_MAP[keyCode];
        if (!m) return;
        if (!m.repeat && ctx.pressedProp(m.prop)) return;
        wsSend(UINT8[m.op]);
        ctx.setPressed(m.prop, 1);
    }

    function handleKeyUp(keyCode) {
        let m = KEY_MAP[keyCode];
        if (!m) return;
        if (m.releaseOp) wsSend(UINT8[m.releaseOp]);
        ctx.setPressed(m.prop, 0);
    }

    function spectate() {
        wsSend(UINT8[1]);
    }

    function ping() {
        wsSend(UINT8[254]);
    }

    function resetKeysState() {
        for (let keyCode in KEY_MAP) ctx.setPressed(KEY_MAP[keyCode].prop, 0);
    }

    function clearPing() {
        if (ctx.stats.pingLoopId) {
            clearInterval(ctx.stats.pingLoopId);
            ctx.stats.pingLoopId = null;
        }
    }

    return {
        engine: "ogar",
        KEY_MAP,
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
