// Vanilla Agar.io 官方協議 (protocol v4) 模組
// 介面與 protocolOgar 對齊：init/onOpen/parseMessage/sendMouseMove/sendPlay/sendChat/
//   handleKeyDown/handleKeyUp/spectate/ping/resetKeysState/clearPing
// 依舊版 main_out.js $a/ab/Xa 與 protocolOgar 共用 wire 格式（與原生 agar.io 一致）：
//   握手 ver=4, key=673720361, 全 little-endian
//   0x10: eatCount:U16 ; [killer:U32,killed:U32]* ; while(id:U32!=0): x:I32,y:I32,s:U16,flags:U8
//        flags bit: 0x01 jagged/anomaly, 0x02 updColor(3 byte RGB), 0x04 updSkin(UTF8), 0x08 updName(UTF8),
//                   0x10 agitated, 0x40 ejected, 0x80 food；末尾 U16 disappear count + U32 ids
//        skin/name 都用 getStringUTF8 (null-terminated UTF-8)；ogar/vanilla wire 同
//   0x11: x,y,z × float32 (vanilla 永遠送 12 byte；v4 並無 ogar 的 autoZoom 條件)
//   0x12: clear all, 0x14: clear mine, 0x15: Int16×2 spectate shift, 0x20: add owned cell(U32 id)
//   0x31: FFA leaderboard — U32 count, [U32 me flag, UTF8 name]* (vanilla 規格，無 id)
//   0x32: pie leaderboard — U32 count + count× float32
//   0x40: 33-byte 短包只到 borders；完整包後接 U32 gameType + UTF8 serverName。
//        原生 vanilla 行為：只有 serverName 包含 "MultiOgar" 才啟動 ping 迴圈（vanilla 不需要 ping）。
//        對齊 agar 舊版「非 MOE 不啟 ping」邏輯，External Legacy Server (非 MOE) 因此不送 0xFE ping → 避免無謂 wsSend 卡頓
//        並解掉 P0.5 強制 v4 ping 導致棉被變卡的回歸。

var protocolV4 = (function () {
    const UINT8_254 = new Uint8Array([254, 4, 0, 0, 0]);              // ver = 4 (LE)
    const UINT8_KEY = new Uint8Array([255, 0xF9, 0x01, 0xA1, 0x28]); // key = 673720361 (LE)

    const UINT8 = {
        1: new Uint8Array([1]),    // spectate
        17: new Uint8Array([17]),  // split (space)
        21: new Uint8Array([21]),  // eject ('w')
        18: new Uint8Array([18]),  // Q press (舊版用，通常可不送)
        19: new Uint8Array([19]),  // Q release
        254: new Uint8Array([254]) // ping (bare)
    };

    // v4 只認這幾個鍵；其它 MultiOgar 小弟鍵 22~43 全 no-op（UI 仍可按但送不出去）
    const KEY_MAP = {
        32: { prop: 'space', op: 17, repeat: false },
        87: { prop: 'w',     op: 21, repeat: true  },
        81: { prop: 'q',     op: 18, repeat: false, releaseOp: 19 }
    };

    let ctx = null;
    function init(_ctx) { ctx = _ctx; }

    function wsSend(data) { return ctx.wsSend(data); }

    let pingLoopStarted = false;

    function onOpen() {
        ctx.onConnected();
        wsSend(UINT8_254);   // 0xFE 04 00 00 00
        wsSend(UINT8_KEY);   // 0xFF key=673720361
    }

    function parseMessage(data) {
        const syncUpdStamp = ctx.syncUpdStamp();
        const view = new DataView(data.data);
        const bb = view.byteLength;
        let o = 0;
        // 舊版協議：開頭若為 240 (0xF0) 表示 ping tick header，跳 5 byte
        if (view.getUint8(o) === 240) o += 5;
        const packetId = view.getUint8(o++);
        const cells = ctx.cells, leaderboard = ctx.leaderboard, border = ctx.border,
              target = ctx.target, stats = ctx.stats, chat = ctx.chat;

        switch (packetId) {
            case 0x10: { // cell update (vanilla agar.io Update nodes)
                // vanilla 0x10 二進位格式（與舊版 main_out.js $a/ab 對齊，權威實作）：
                //   eatCount: Uint16 ; [killer:Uint32, killed:Uint32] * eatCount
                //   while (id:Uint32 != 0):
                //     x:Int32, y:Int32, s:Uint16, flags:Uint8
                //     color=updColor ? bytesToColor(R,G,B 各 1 byte) : null
                //     skin =updSkin  ? getStringUTF8 (null-terminated)
                //     name =updName  ? getStringUTF8 (null-terminated)
                //     flags bit0=anomaly/virus, 0x02=updColor, 0x04=updSkin, 0x08=updName,
                //                 0x10=agitated, 0x40=ejected, 0x80=food
                //   disappearCount: Uint16 ; [id:Uint32] * disappearCount
                // （舊版 V3 把欄位誤當成 0x02/0x04/0x08 各跟 4/8/16 byte extra 兩者完全不同；
                //  那個是 MultiOgar ext flags 不是 vanilla。棉被 server 非 MOE → 用原生 vanilla 格式）
                let reader2 = new Reader(view, o, true);
                let killer, killed, id, x, y, s, flags, cell, updColor, updName, updSkin,
                    count, color, name, skin;
                count = reader2.getUint16();
                for (let i = 0; i < count; i++) {
                    killer = reader2.getUint32();
                    killed = reader2.getUint32();
                    let _cell = cells.byId.get(killed);
                    if (!cells.byId.has(killer) || !cells.byId.has(killed)) continue;
                    if (cells.mine.includes(killer) && syncUpdStamp - (_cell ? _cell.born : 0) > 100)
                        ctx.postSound(_cell && _cell.s < 20 ? "pellet" : "eat");
                    _cell && _cell.destroy(killer);
                }
                while (true) {
                    id = reader2.getUint32();
                    if (id === 0) break;
                    x = reader2.getInt32();
                    y = reader2.getInt32();
                    s = reader2.getUint16();
                    flags = reader2.getUint8();
                    updColor = !!(flags & 0x02);
                    updSkin = !!(flags & 0x04);
                    updName = !!(flags & 0x08);
                    color = updColor ? bytesToColor(reader2.getUint8(), reader2.getUint8(), reader2.getUint8()) : null;
                    skin = updSkin ? reader2.getStringUTF8() : null;
                    name = updName ? reader2.getStringUTF8() : null;
                    // 把 vanilla flags 對齊 gameWorker Cell 的 jagged 判定（0x1 jagged + 0x10 agitated 視為 jagged）
                    let cellFlags = 0;
                    if (flags & 0x01) cellFlags |= 0x01;
                    if (flags & 0x10) cellFlags |= 0x10;
                    if (cells.byId.has(id)) {
                        cell = cells.byId.get(id);
                        cell.update(syncUpdStamp);
                        cell.updated = syncUpdStamp;
                        cell.ox = cell.x; cell.oy = cell.y; cell.os = cell.s;
                        cell.nx = x; cell.ny = y; cell.ns = s;
                        if (color) cell.setColor(color);
                        if (skin) cell.setSkin(skin);
                        if (name) cell.setName(name);
                        cell.jagged = !!(cellFlags & 0x01) || !!(cellFlags & 0x10);
                    } else {
                        cell = new Cell(id, x, y, s, name, color, skin, cellFlags);
                        cells.byId.set(id, cell);
                        cells.list.push(cell);
                    }
                }
                // 末尾 destroy 用 Uint16 count（v4 = vanilla 規格；不是 ogar 的 Uint16+getUint32
                // 也不似 V3 舊版的 Uint32）
                let dcount = reader2.getUint16();
                for (let i = 0; i < dcount; i++) {
                    let did = reader2.getUint32();
                    if (cells.byId.has(did) && !cells.byId.get(did).destroyed) cells.byId.get(did).destroy(null);
                }
                o = reader2._o;
                break;
            }
            case 0x11: { // viewport/zoom (vanilla 永遠送 12 byte：x,y,z × float32)
                target.x = view.getFloat32(o, true); o += 4;
                target.y = view.getFloat32(o, true); o += 4;
                target.z = view.getFloat32(o, true); o += 4;
                break;
            }
            case 0x12: { // case 18 vanilla: clear all cells (full reset)
                for (let cell of cells.byId.values()) cell.destroy(null);
                cells.mine = [];
                break;
            }
            case 0x14: { // case 20 vanilla: clear owned cells
                cells.mine = [];
                break;
            }
            case 0x15: { // case 21 vanilla: spectate shift (Int16×2 平移相機目標)
                let dx = view.getInt16(o, true); o += 2;
                let dy = view.getInt16(o, true); o += 2;
                target.x += dx;
                target.y += dy;
                break;
            }
            case 0x20: { // case 32 vanilla: add owned cell
                cells.mine.push(view.getUint32(o, true)); o += 4;
                break;
            }
            case 0x31: { // case 49 vanilla: FFA leaderboard (Uint32 count; 4-byte me flag + UTF8 null-terminated name)
                leaderboard.items = [];
                leaderboard.type = "ffa";
                let reader3 = new Reader(view, o, true);
                let n = reader3.getUint32();
                for (let i = 0; i < n; i++) {
                    let id = reader3.getUint32();
                    let me = !!reader3.getUint32();
                    let nm = reader3.getStringUTF8() || "未命名細胞";
                    leaderboard.items.push({ me, name: nm });
                }
                o = reader3._o;
                ctx.drawLeaderboard();
                break;
            }
            case 0x32: { // case 50 vanilla: pie / teams leaderboard
                leaderboard.items = [];
                leaderboard.type = "pie";
                let n = view.getUint32(o, true); o += 4;
                for (let i = 0; i < n; i++) {
                    leaderboard.items.push(view.getFloat32(o, true)); o += 4;
                }
                ctx.drawLeaderboard();
                break;
            }
            case 0x40: { // case 64 vanilla: border
                border.left = view.getFloat64(o, true); o += 8;
                border.top = view.getFloat64(o, true); o += 8;
                border.right = view.getFloat64(o, true); o += 8;
                border.bottom = view.getFloat64(o, true); o += 8;
                border.width = border.right - border.left;
                border.height = border.bottom - border.top;
                border.centerX = (border.left + border.right) / 2;
                border.centerY = (border.top + border.bottom) / 2;
                if (bb === 33) break;       // 33-byte 短包，到此為止（無 gameType/serverName）
                if (!ctx.mapCenterSet()) {
                    ctx.setMapCenter(border.centerX, border.centerY);
                }
                // vanilla full border 後接：Uint32 gameType + getStringUTF8(serverName)
                // 原生 vanilla ~/.test(serverName=含 "MultiOgar") 才啟 ping 迴圈；
                // External Legacy Server非 MOE → serverName 不含 "MultiOgar" → 永遠不啟動 v4 ping。
                // 對齊 agar.dctggest 舊版行為，移除 P0.5 強制 ping 以避免卡頓 + 無謂 wsSend
                let r4 = new Reader(view, o, true);
                r4.getUint32();            // gameType (未使用)
                let serverName = "";
                try { serverName = r4.getStringUTF8(); } catch (e) {}
                if (serverName && /MultiOgar/.test(serverName) && !pingLoopStarted) {
                    pingLoopStarted = true;
                    stats.pingLoopId = setInterval(() => {
                        wsSend(UINT8[254]);
                        stats.pingLoopStamp = Date.now();
                    }, 2000);
                }
                o = r4._o;
                break;
            }
            case 0xFE: { // 0xFE: vanilla 握手 ack / version echo；非 stats JSON，忽略
                break;
            }
            case 0x63: { // chat: v4 沒聊天；若收到就忽略
                break;
            }
            default:
                // 不認識的封包一律忽略（修：原本 ogar 在此 wsCleanup() 會斷線）
                break;
        }
    }

    function clampInt16(v) {
        if (v > 32767) v = 32767;
        if (v < -32768) v = -32768;
        return v | 0;
    }

    function sendMouseMove(x, y) {
        // v4 mouse packet: 0x10 | float64 x | float64 y | uint32 0 (看舊版 L() — 用 float64！)
        // 舊版 L: a.setUint8(0, 16); a.setFloat64(1, Y, !0); a.setFloat64(9, Z, !0); a.setUint32(17, 0, !0)
        // 注意：v4 的 0x10 是用 float64 座標送滑鼠，不是 int16！
        let writer = new Writer(1);
        writer.setUint8(0x10);
        writer.setFloat64(x);
        writer.setFloat64(y);
        writer.setUint32(0);
        wsSend(writer);
    }

    function toVanillaSkinSyntax(name) {
        // 前端 buildPlayerName 組出 "<skin>name"（ogar 語法，server 解析後廣播 skin 欄位）。
        // vanilla v4 server 不解析 <> 前綴，但會透傳整個字串給其他玩家；
        // 其他玩家由 Cell.setName 內建的 /\{([\s\S]*?)\}/ 規則抓出 {skin} 並 setSkin，
        // 所以送出前把 <skin>name 改成 {skin}name，靠字串透傳讓所有玩家都能顯示 skin。
        if (!name) return name;
        if (name.charAt(0) === "<") {
            let i = name.indexOf(">");
            if (i > 0) return "{" + name.slice(1, i) + "}" + name.slice(i + 1);
        }
        return name;
    }

    function sendPlay(name, spawnTarget) {
        let pure = toVanillaSkinSyntax(name);
        // v4 setNick (舊 Ka): 0x00 | charCode(每字 UTF-16 LE uint16) 直到播完，無 null terminator
        // 嚴格比對舊版 main_out.js 的 Ka：
        //   a = O(1 + 2 * F.length); a.setUint8(0, 0);
        //   for b: a.setUint16(1 + 2*b, F.charCodeAt(b), !0); P(a)
        let len = pure ? pure.length : 0;
        let writer = new Writer(1);
        writer.setUint8(0x00);
        for (let i = 0; i < len; i++) writer.setUint16(pure.charCodeAt(i));
        wsSend(writer);
        // v4 不支援 spawnTarget，忽略
    }

    function sendChat(text) {
        // vanilla 沒聊天，no-op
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
        pingLoopStarted = false;
        if (stats.pingLoopId) {
            clearInterval(stats.pingLoopId);
            stats.pingLoopId = null;
        }
    }

    return {
        engine: "v4",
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
