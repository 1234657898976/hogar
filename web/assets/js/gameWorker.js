"use strict";

// Worker base URL = assets/js/gameWorker.js，相對路徑以此為基準。
// 先嘗試相對 worker 的 vendor/gifuct.js（正確），再 fallback 兩條文件根路徑。
try { importScripts("vendor/gifuct.js"); } catch (e) { try { importScripts("assets/js/vendor/gifuct.js"); } catch (e2) {} }
var gifuct = self.gifuct;
try {
    // 相對路徑是針對 Worker 腳本位置 (assets/js/) 解析的 — 與上方 gifuct.js 載入方式相同
    importScripts(
        "webglRenderer.js?v=gl6",
        "protocols/protocolBase.js",
        "protocols/protocolOgar.js",
        "protocols/protocolV4.js",
        "protocols/protocolAgar2.js"
    );
} catch (e) {
    // 退路：嘗試從文件根 (document base) 解析
    try {
        importScripts(
            "assets/js/webglRenderer.js?v=gl6",
            "assets/js/protocols/protocolBase.js",
            "assets/js/protocols/protocolOgar.js",
            "assets/js/protocols/protocolV4.js",
            "assets/js/protocols/protocolAgar2.js"
        );
    } catch (e2) {
        self.postMessage({ cmd: "chatUpdate", _err: "import protocols failed: " + (e && e.message || String(e)) + " / " + (e2 && e2.message || String(e2)) });
    }
}

let config = {
    drawBackground: true,
    drawCells: true,
    transparentBg: false,
    hasConnection: true,
    drawUI: true
};

let syncUpdStamp = Date.now();
let syncAppStamp = Date.now();
let mainCanvas = null;
let mainCtx = null;
let glRenderer = null;
let renderScale = 1.0;
let _hudCanvas = null;
let _hudCtx = null;
let _hudGen = 0;
let _lastHudAt = 0;
let _minimapDynCanvas = null;
let _minimapDynCtx = null;
let _minimapDynGen = 0;
let _minimapFrame = 0;
let _statsGen = 0;
let _lbGen = 0;
let _chatGen = 0;
let _bgWorkerCacheKey = "";
let _defaultCellRgb = [1, 1, 1];
let _defaultCellSRgb = [1, 1, 1];
let manualZoom = false;
let autoZoomEnabled = false;
let cameraOffsetX = 0;
let cameraOffsetY = 0;
let stitchedMode = false;
let stitchedZoom = 1;
let stitchedCenterX = 0;
let stitchedCenterY = 0;
let renderPaused = false;
let rafPending = false;
let _mineSet = new Set();
let _nonFoodDraw = [];
let _foodBatches = new Map();
let _foodBatchColors = [];
let _foodSpriteCache = new Map();
let _minimapBgCanvas = null;
let _minimapBgKey = "";
let _lastCamPostKey = "";
const SKIN_FETCH_CONCURRENCY = 4;
let _skinFetchActive = 0;
let _skinFetchQueue = [];
let _jaggedUnitCache = new Map();
let _viewMinX = -1e9, _viewMaxX = 1e9, _viewMinY = -1e9, _viewMaxY = 1e9;

function getFoodSprite(color) {
    let spr = _foodSpriteCache.get(color);
    if (spr) return spr;
    try {
        spr = new OffscreenCanvas(32, 32);
        let c = spr.getContext("2d");
        c.fillStyle = color;
        c.beginPath();
        c.arc(16, 16, 15, 0, PI_2, false);
        c.fill();
        _foodSpriteCache.set(color, spr);
        return spr;
    } catch (e) {
        return null;
    }
}

function enqueueSkinFetch(task) {
    if (_skinFetchActive < SKIN_FETCH_CONCURRENCY) {
        _skinFetchActive++;
        task(_onSkinFetchDone);
    } else {
        _skinFetchQueue.push(task);
    }
}

function _onSkinFetchDone() {
    _skinFetchActive--;
    while (_skinFetchActive < SKIN_FETCH_CONCURRENCY && _skinFetchQueue.length > 0) {
        let next = _skinFetchQueue.shift();
        _skinFetchActive++;
        next(_onSkinFetchDone);
    }
}

function scheduleDraw() {
    if (renderPaused || rafPending) return;
    rafPending = true;
    requestAnimationFrame(drawGame);
}

function makeCircularSkin(bmp) {
    if (!bmp || !bmp.width || !bmp.height) return null;
    try {
        let dim = Math.min(128, Math.max(bmp.width, bmp.height));
        let cv = new OffscreenCanvas(dim, dim);
        let c = cv.getContext("2d");
        c.beginPath();
        c.arc(dim / 2, dim / 2, dim / 2, 0, PI_2, false);
        c.closePath();
        c.clip();
        c.drawImage(bmp, 0, 0, dim, dim);
        return cv;
    } catch (e) {
        return null;
    }
}

function getJaggedUnit(points) {
    let tbl = _jaggedUnitCache.get(points);
    if (tbl) return tbl;
    tbl = new Float32Array(points * 2);
    let inc = PI_2 / points;
    for (let i = 0; i < points; i++) {
        let a = i * inc;
        tbl[i * 2] = Math.sin(a);
        tbl[i * 2 + 1] = Math.cos(a);
    }
    _jaggedUnitCache.set(points, tbl);
    return tbl;
}

const CELL_POINTS_MIN = 5;
const CELL_POINTS_MAX = 120;
const PI_2 = Math.PI * 2;
const SKIN_URL = "/skins/";
// UINT8_254/255、UINT8、KEY_MAP、Reader、Writer、bytesToColor 已搬到 protocols/（base/ogar/v4）
// 主檔只保留 colorToBytes/darkenColor（被 Cell.setColor/cellBorderColor 用到）

function colorToBytes(color) {
    if (color.length === 4) return {
        r: parseInt(color[1] + color[1], 16),
        g: parseInt(color[2] + color[2], 16),
        b: parseInt(color[3] + color[3], 16)
    };
    else if (color.length === 7) return {
        r: parseInt(color[1] + color[2], 16),
        g: parseInt(color[3] + color[4], 16),
        b: parseInt(color[5] + color[6], 16)
    };
    throw new Error(`Invalid color: ${color}!`);
}

function darkenColor(color) {
    let c = colorToBytes(color);
    return bytesToColor(c.r * .9, c.g * .9, c.b * .9);
}

function swapPopValue(arr, val) {
    let i = arr.indexOf(val);
    if (i === -1) return false;
    arr[i] = arr[arr.length - 1];
    arr.pop();
    return true;
}

function cleanupObject(object) {
    for (let i in object) delete object[i];
}

let cells = Object.create({
    mine: [],
    byId: new Map(),
    list: [],
});
let border = Object.create({
    left: -2000,
    right: 2000,
    top: -2000,
    bottom: 2000,
    width: 4000,
    height: 4000,
    centerX: -1,
    centerY: -1
});
let leaderboard = Object.create({
    type: NaN,
    items: null,
    canvas: null,
    teams: ["#F33", "#3F3", "#33F"]
});
let chat = Object.create({
    messages: [],
    waitUntil: 0,
    canvas: null,
    visible: 0,
});
let stats = Object.create({
    framesPerSecond: 0,
    latency: NaN,
    supports: null,
    info: null,
    pingLoopId: NaN,
    pingLoopStamp: null,
    canvas: null,
    visible: 0,
    score: NaN,
    maxScore: 0
});
let ws = null;
let transportMode = "ws";
let rtcActive = false;
let rtcFallbackForced = false;
let lastServerObj = null;
let spawnTarget = null;
let WS_URL = null;
let isConnected = 0;
let disconnectDelay = 1000;
let mapCenterSet = 0;
let _drawList = [];      // 持久化 drawList，避免每幀重新分配
let _sortFrame = 0;      // sort節流計數
let camera = {
    x: 0,
    y: 0,
    z: 1,
    zScale: 1,
    viewMult: 1
};
let target = {
    x: 0,
    y: 0,
    z: 1
};
let mouse = {
    x: 0,
    y: 0,
    z: 1
};
let settings = {
    showSkins: true,
    showNames: true,
    showColor: true,
    hideChat: false,
    showMinimap: true,
    hideGrid: false,
    hideFood: false,
    hideStats: false,
    showMass: false,
    darkTheme: false,
    cellBorders: true,
    jellyPhysics: false,
    showTextOutline: true,
    transparency: false,
    mapBorders: false,
    sectors: false,
    showPos: false,
    gifSpeed: 1,
    gifFreezeFirst: false,
};
let pressed = {};
// 初始 pressed 字典涵蓋 ogar + v4 兩個協議的所有按鍵 prop（importScripts 已載入）
let _wasAlive = false;
function _initPressedKeys() {
    let keyMaps = [];
    if (typeof protocolOgar  !== "undefined" && protocolOgar.KEY_MAP)  keyMaps.push(protocolOgar.KEY_MAP);
    if (typeof protocolV4    !== "undefined" && protocolV4.KEY_MAP)    keyMaps.push(protocolV4.KEY_MAP);
    if (typeof protocolAgar2 !== "undefined" && protocolAgar2.KEY_MAP) keyMaps.push(protocolAgar2.KEY_MAP);
    for (let km of keyMaps) for (let keyCode in km) pressed[km[keyCode].prop] = 0;
}
_initPressedKeys();
// 重新清空所有 prop = 0（用於 wsInit 切 protocol / resetKeys cmd，避免殘留）
function _resetAllPressedKeys() {
    for (let p in pressed) pressed[p] = 0;
}
let loadedSkins = {};
// loadedSkins LRU：避免長時間遊玩不斷載入新皮膚而 OOM
const SKIN_LRU_MAX = 256;        // 最多快取 skin 數（涵蓋內建 204 張 bot skin 避免抖動）
const SKIN_LRU_MAX_BYTES = 80 * 1024 * 1024; // 累積 bitmap 逼近值上限（80MB）
let _skinLruOrder = [];        // 由舊到新排序的 skin name
let _skinLruBytes = 0;
let _skinWarnedSet = new Set();  // 已警告過的 skinName（同 session 只 warn 一次，避免每幀氾濫卡 worker→主線）
function _warnOnceSkin(kind, skinName, url, err) {
    let key = kind + "|" + skinName;
    if (_skinWarnedSet.has(key)) return;
    _skinWarnedSet.add(key);
    try { console.warn(kind + ": " + skinName + " url=" + url + " err=" + (err && err.message || err)); } catch (e) {}
}
function _estBitmapBytes(width, height) {
    // RGBA 4 bytes/pixel
    return (width && height) ? (width * height * 4) : 0;
}
function _skinLruTouch(name,skin) {
    // 把 name 移到最新位置
    let i = _skinLruOrder.indexOf(name);
    if (i !== -1) _skinLruOrder.splice(i, 1);
    else if (skin) {
        _skinLruBytes += _estBitmapBytes(skin.width, skin.height) * (skin.isGif && skin.frames ? skin.frames.length : 1);
    }
    _skinLruOrder.push(name);
    // 釋放過舊的
    while (_skinLruOrder.length > SKIN_LRU_MAX || _skinLruBytes > SKIN_LRU_MAX_BYTES) {
        if (_skinLruOrder.length <= 1) break; // 至少保留當前
        let old = _skinLruOrder.shift();
        let s = loadedSkins[old];
        if (s) {
            let n = (s.isGif && s.frames) ? s.frames.length : 1;
            _skinLruBytes -= _estBitmapBytes(s.width, s.height) * n;
            if (s.isGif && s.frames) {
                for (let f of s.frames) { try { if (f && f.close) f.close(); } catch (e) {} }
            } else if (s.bitmap && s.bitmap.close) {
                try { s.bitmap.close(); } catch (e) {}
            }
            if (s.circleFrames) {
                for (let cf of s.circleFrames) { try { if (cf) { cf.width = 0; cf.height = 0; } } catch (e) {} }
            }
            if (s.circleCanvas) {
                try { s.circleCanvas.width = 0; s.circleCanvas.height = 0; } catch (e) {}
            }
        }
        delete loadedSkins[old];
    }
}
let overlayShown = 0;
let isTyping = 0;
let cachedNames = {};
let cachedMass = {};
const CACHED_NAMES_MAX = 500;   // 最多快取 names 數（避免 RAM 爆量）
let cacheCleanupTick = 0;       // cacheCleanup 節流計數
let lbColorValue = "";
let nameColorValue = "";
let cellBorderColorValue = "";
let _strokeColorCacheKey = null;  // 預先組好的 strokeStyle 字串
let _strokeColorCacheIsValid = false;
let soundsVolumeValue = 0.5;
let containerId = "A";
let ringColorActive = "#FF0000";
let ringColorInactive = "#0088FF";
let ringWidth = 6;
let isActiveContainer = true;
let chatHistoryMode = false;

// ============================================================
// 協議抽象：proto 是目前生效的協議模組（protocolOgar 或 protocolV4），
// 透過 ctx 物件與主檔共享 cells/leaderboard/border/stats/chat/target 等
// 狀態及 wsSend/postSound/drawXXX 等 hooks。
// importScripts 在檔首已載入 protocolOgar/protocolV4 全域變數。
// ============================================================
let proto = (typeof protocolOgar !== "undefined") ? protocolOgar : null;

let ctx = null;
function buildCtx() {
    return {
        wsSend,
        cells, leaderboard, border, target, stats, chat,
        syncUpdStamp: () => syncUpdStamp,
        autoZoomEnabled: () => autoZoomEnabled,
        mapCenterSet: () => mapCenterSet,
        setMapCenter: (x, y) => {
            mapCenterSet = 1;
            camera.x = target.x = x;
            camera.y = target.y = y;
            camera.z = target.z = 1;
        },
        postSound: (type) => self.postMessage({ cmd: "playSound", type }),
        drawLeaderboard, drawChat, drawStats,
        // 連線 lifecycle hooks
        onConnected: () => {
            isConnected = 1;
            disconnectDelay = 1000;
            self.postMessage({ cmd: "status", text: "connected" });
        },
        cleanupSocket: () => wsCleanup(),
        // 鍵盤 pressed 狀態 hook
        pressedProp: (prop) => pressed[prop],
        setPressed: (prop, val) => { pressed[prop] = val; }
    };
}

function wsCleanup() {
    if (rtcActive || transportMode === "p2p") {
        rtcActive = false;
        self.postMessage({ cmd: "rtcClose" });
    }
    if (!ws) return;
    ws.onopen = null;
    ws.onmessage = null;
    ws.onerror = null;
    ws.onclose = null;
    ws.close();
    ws = null;
}

function openWebSocketDirect(fullAddr) {
    transportMode = "ws";
    rtcActive = false;
    ws = new WebSocket(WS_URL = fullAddr);
    ws.binaryType = "arraybuffer";
    ws.onopen = () => { if (proto) proto.onOpen(); };
    ws.onmessage = (e) => {
        syncUpdStamp = Date.now();
        if (proto) proto.parseMessage(e);
    };
    ws.onerror = wsError;
    ws.onclose = wsClose;
}

function wsInit(serverObj) {
    wsCleanup();
    gameReset();
    if (proto && proto.clearPing) proto.clearPing();
    let addr, engine;
    if (serverObj && typeof serverObj === "object") {
        addr = serverObj.address;
        engine = serverObj.engine;
        lastServerObj = serverObj;
    } else {
        addr = serverObj;
        engine = "ogar";
        lastServerObj = { address: addr, engine: engine };
    }
    // 依 engine 切換 proto
    if (engine === "agar2" && typeof protocolAgar2 !== "undefined") proto = protocolAgar2;
    else if (engine === "v4" && typeof protocolV4 !== "undefined") proto = protocolV4;
    else if (engine === "ogar" && typeof protocolOgar !== "undefined") proto = protocolOgar;
    else proto = (typeof protocolAgar2 !== "undefined") ? protocolAgar2 : (typeof protocolOgar !== "undefined") ? protocolOgar : (typeof protocolV4 !== "undefined" ? protocolV4 : null);

    let cc = (serverObj && serverObj.clientConfig) || null;
    if (proto === protocolAgar2 && proto.setNetConfig && cc) {
        proto.setNetConfig(cc);
    }

    if (!ctx) ctx = buildCtx();
    if (proto && proto.init) proto.init(ctx);
    _resetAllPressedKeys();

    self.postMessage({ cmd: "status", text: "connecting" });
    let fullAddr = addr;
    if (!/^wss?:\/\//i.test(fullAddr)) {
        let wsProto = self.location.protocol === "https:" ? "wss://" : "ws://";
        fullAddr = wsProto + self.location.host + (fullAddr.charAt(0) === '/' ? fullAddr : '/' + fullAddr);
    }
    WS_URL = fullAddr;

    // 支援以 CF/HTTPS 網域信令建立 WebRTC P2P 直連，關閉或失敗自動退回 WS
    let wantP2P = (engine === "agar2") && cc && cc.p2pEnabled === true && cc.clientP2P !== false && !rtcFallbackForced && config.hasConnection;
    if (wantP2P) {
        transportMode = "p2p";
        rtcActive = false;
        let httpProto = self.location.protocol === "https:" ? "https://" : "http://";
        let offerUrl = httpProto + self.location.host + "/rtc-offer";
        self.postMessage({
            cmd: "rtcConnect",
            url: offerUrl,
            stunUrls: cc.p2pStunUrls || null
        });
        return;
    }
    openWebSocketDirect(fullAddr);
}

function wsError(error) {
    self.postMessage({ cmd: "error", text: "連線錯誤" });
}

function wsClose(e) {
    isConnected = 0;
    rtcActive = false;
    target.x = camera.x;
    target.y = camera.y;
    target.z = 1;
    manualZoom = false;
    wsCleanup();
    gameReset();
    self.postMessage({ cmd: "status", text: "disconnected" });
    let migrating = !!(e && (e.code === 4010 || e.migrating));
    let retryMs = migrating ? 150 : (disconnectDelay *= 1.5);
    setTimeout(() => {
        if ((ws && ws.readyState === 1) || rtcActive) return;
        wsInit(lastServerObj || { address: WS_URL, engine: proto ? proto.engine : "ogar" });
    }, retryMs);
}

function wsSend(data) {
    if (transportMode === "p2p" && rtcActive) {
        let out = data.build ? data.build() : data;
        let ab = out instanceof ArrayBuffer ? out.slice(0) : out.buffer.slice(out.byteOffset, out.byteOffset + out.byteLength);
        self.postMessage({ cmd: "rtcSend", data: ab }, [ab]);
        return;
    }
    if (!ws) return;
    if (ws.readyState !== 1) return;
    if (data.build) ws.send(data.build());
    else ws.send(data);
}

// 注意：協議解析（wsMessage）、握手（wsOpen）、sendMouseMove/sendPlay/sendChat/handleKeyDown/Up
// 已搬到 protocols/protocolBase.js + protocolOgar.js + protocolV4.js，
// 透過 proto + ctx 機制呼叫（wsInit 已組裝）。

function gameReset() {
    let lbCanvas = leaderboard.canvas;
    let chCanvas = chat.canvas;
    let stCanvas = stats.canvas;
    cleanupObject(cells);
    cleanupObject(border);
    cleanupObject(leaderboard);
    cleanupObject(chat);
    cleanupObject(stats);
    leaderboard.canvas = lbCanvas || new OffscreenCanvas(1, 1);
    chat.canvas = chCanvas || new OffscreenCanvas(1, 1);
    stats.canvas = stCanvas || new OffscreenCanvas(1, 1);
    leaderboard.teams = ["#F33", "#3F3", "#33F"];
    leaderboard.type = NaN;
    chat.messages = [];
    chat.waitUntil = 0;
    chat.visible = 0;
    leaderboard.items = [];
    leaderboard.visible = 0;
    stats.visible = 0;
    stats.latency = NaN;
    stats.score = NaN;
    stats.maxScore = 0;
    stats.framesPerSecond = 0;
    cells.mine = [];
    cells.byId = new Map();
    cells.list = [];
    _drawList = [];   // 重設 drawList 節流快取
    _sortFrame = 0;
    camera.x = camera.y = target.x = target.y = 0;
    camera.z = target.z = 1;
    mapCenterSet = 0;
    _wasAlive = false;
    _lastCamPostKey = "";
    if (proto && proto.clearPing) proto.clearPing();
}

function toCamera(ctx) {
    if (stitchedMode) {
        ctx.translate(mainCanvas.width / 2, mainCanvas.height / 2);
        ctx.scale(stitchedZoom, stitchedZoom);
        ctx.translate(-stitchedCenterX, -stitchedCenterY);
    } else {
        ctx.translate(mainCanvas.width / 2 + cameraOffsetX, mainCanvas.height / 2 + cameraOffsetY);
        scaleForth(ctx);
        ctx.translate(-camera.x, -camera.y);
    }
}

function scaleForth(ctx) {
    ctx.scale(camera.z, camera.z);
}

function scaleBack(ctx) {
    ctx.scale(camera.zScale, camera.zScale);
}

function fromCamera(ctx) {
    if (stitchedMode) {
        ctx.translate(stitchedCenterX, stitchedCenterY);
        ctx.scale(1 / stitchedZoom, 1 / stitchedZoom);
        ctx.translate(-mainCanvas.width / 2, -mainCanvas.height / 2);
    } else {
        ctx.translate(camera.x, camera.y);
        scaleBack(ctx);
        ctx.translate(-mainCanvas.width / 2 - cameraOffsetX, -mainCanvas.height / 2 - cameraOffsetY);
    }
}

function drawChat() {
    if (!chat.messages.length && !settings.hideChat) return;
    _chatGen++;
    let canvas = chat.canvas,
        ctx = canvas.getContext("2d"),
        maxMessages = chatHistoryMode ? 50 : 15,
        latestMessages = chat.messages.slice(-maxMessages),
        lines = [],
        len = latestMessages.length;
    for (let i = 0; i < len; i++) lines.push([
        { text: latestMessages[i].name, color: latestMessages[i].color },
        { text: " " + latestMessages[i].message, color: settings.darkTheme ? "#FFF" : "#000" }
    ]);
    let width = 0,
        height = 20 * len + 2;
    for (let i = 0; i < len; i++) {
        let thisLineWidth = 0,
            complexes = lines[i];
        for (let j = 0; j < complexes.length; j++) {
            ctx.font = "18px Ubuntu";
            complexes[j].width = ctx.measureText(complexes[j].text).width;
            thisLineWidth += complexes[j].width;
        }
        width = Math.max(thisLineWidth, width);
    }
    canvas.width = width;
    canvas.height = height;
    for (let i = 0; i < len; i++) {
        width = 0;
        let complexes = lines[i];
        for (let j = 0; j < complexes.length; j++) {
            ctx.font = "18px Ubuntu";
            ctx.fillStyle = complexes[j].color;
            ctx.fillText(complexes[j].text, width, 20 * (1 + i));
            width += complexes[j].width;
        }
    }
    self.postMessage({ cmd: "chatUpdate" });
}

function drawStats() {
    if (!stats.info || settings.hideStats) return stats.visible = 0;
    stats.visible = 1;
    _statsGen++;
    let canvas = stats.canvas,
        ctx = canvas.getContext("2d");
    ctx.font = "14px Ubuntu";
    if (typeof stats.info.botsTotal === "undefined") stats.info.botsTotal = 0;
    if (typeof stats.info.playersDead === "undefined") stats.info.playersDead = 0;
    let rows = [
            `${stats.info.name} (${stats.info.mode})`,
            `${stats.info.playersTotal} / ${stats.info.playersLimit} 玩家`,
            `${stats.info.playersAlive} 遊玩中`,
            `${stats.info.playersDead} 死亡`,
            `${stats.info.playersSpect} 觀戰中`,
            `${stats.info.botsTotal} 機器人`,
            `${(stats.info.update * 2.5).toFixed(1)}% 記憶體負載`,
            `${prettyPrintTime(stats.info.uptime)} 運行時間`
        ],
        width = 0;
    for (let i = 0; i < rows.length; i++) width = Math.max(width, 2 + ctx.measureText(rows[i]).width + 2);
    canvas.width = width;
    canvas.height = rows.length * (14 + 2);
    ctx.font = "14px Ubuntu";
    ctx.fillStyle = settings.darkTheme ? "#AAA" : "#555";
    ctx.textBaseline = "top";
    for (let i = 0; i < rows.length; i++) ctx.fillText(rows[i], 2, -2 + i * (14 + 2));
}

function prettyPrintTime(seconds) {
    seconds = ~~seconds;
    let minutes = ~~(seconds / 60);
    if (minutes < 1) return "<1 分鐘";
    let hours = ~~(minutes / 60);
    if (hours < 1) return minutes + " 分鐘";
    let days = ~~(hours / 24);
    if (days < 1) return hours + " 小時";
    return days + " 天";
}

function drawLeaderboard() {
    if (Number.isNaN(leaderboard.type)) return leaderboard.visible = 0;
    if (!settings.showNames || !leaderboard.items.length) return leaderboard.visible = 0;
    leaderboard.visible = 1;
    _lbGen++;
    let canvas = leaderboard.canvas,
        ctx = canvas.getContext("2d"),
        len = leaderboard.items.length;
    let compact = leaderboard.type !== "pie" && len > 12;
    let rowH = compact ? 20 : 24;
    let headerH = compact ? 54 : 60;
    let titleFont = compact ? "26px Ubuntu" : "30px Ubuntu";
    let titleY = compact ? 34 : 40;
    let rowFont = compact ? "17px Ubuntu" : "20px Ubuntu";
    let firstRowY = compact ? 58 : 70;
    canvas.width = 250;
    canvas.height = leaderboard.type !== "pie" ? headerH + rowH * len : 240;
    ctx.globalAlpha = .4;
    ctx.fillStyle = "#000";
    ctx.fillRect(0, 0, 250, canvas.height);
    ctx.globalAlpha = 1;
    ctx.fillStyle = "#FFF";
    ctx.font = titleFont;
    ctx.fillText("排行榜", 125 - ctx.measureText("排行榜").width / 2, titleY);
    if (leaderboard.type === "pie") {
        let last = 0;
        for (let i = 0; i < len; i++) {
            ctx.fillStyle = leaderboard.teams[i];
            ctx.beginPath();
            ctx.moveTo(125, 140);
            ctx.arc(125, 140, 80, last, (last += leaderboard.items[i] * PI_2), 0);
            ctx.closePath();
            ctx.fill();
        }
    } else {
        let text, isMe = 0;
        ctx.font = rowFont;
        for (let i = 0; i < len; i++) {
            if (leaderboard.type === "text") text = leaderboard.items[i];
            else {
                text = leaderboard.items[i].name;
                isMe = leaderboard.items[i].me;
            }
            let reg = /\{([\w]+)\}/.exec(text);
            if (reg) text = text.replace(reg[0], "").trim();
            ctx.fillStyle = isMe ? "#" + (!lbColorValue ? "FAA" : lbColorValue) : "#FFF";
            if (leaderboard.type === "ffa") text = (i + 1) + ". " + (text || "未命名細胞");
            ctx.textAlign = "left";
            ctx.fillText(text, 15, firstRowY + rowH * i);
        }
    }
}

function drawGrid() {
    mainCtx.save();
    mainCtx.lineWidth = 1;
    mainCtx.strokeStyle = settings.darkTheme ? "#AAA" : "#000";
    mainCtx.globalAlpha = .2;
    let step = 50,
        i,
        z = stitchedMode ? stitchedZoom : camera.z,
        cx = stitchedMode ? stitchedCenterX : camera.x,
        cy = stitchedMode ? stitchedCenterY : camera.y;
    while (step * z < 10 && step < 400) step *= 2;
    let cW = mainCanvas.width / z,
        cH = mainCanvas.height / z,
        startLeft = (-cx + cW / 2) % step,
        startTop = (-cy + cH / 2) % step;
    mainCtx.scale(z, z);
    mainCtx.beginPath();
    for (i = startLeft; i < cW; i += step) {
        mainCtx.moveTo(i, 0);
        mainCtx.lineTo(i, cH);
    }
    for (i = startTop; i < cH; i += step) {
        mainCtx.moveTo(0, i);
        mainCtx.lineTo(cW, i);
    }
    mainCtx.closePath();
    mainCtx.stroke();
    mainCtx.restore();
}

function hasValidBorder() {
    if (!mapCenterSet || border.width <= 0 || border.height <= 0) return false;
    if (border.centerX === -1 && border.centerY === -1) return false;
    return true;
}

function drawBorders() {
    if (!hasValidBorder() || !settings.mapBorders) return;
    mainCtx.save();
    mainCtx.strokeStyle = '#F00';
    mainCtx.lineWidth = 20;
    mainCtx.lineCap = "round";
    mainCtx.lineJoin = "round";
    mainCtx.beginPath();
    mainCtx.moveTo(border.left, border.top);
    mainCtx.lineTo(border.right, border.top);
    mainCtx.lineTo(border.right, border.bottom);
    mainCtx.lineTo(border.left, border.bottom);
    mainCtx.closePath();
    mainCtx.stroke();
    mainCtx.restore();
}

function drawSectors() {
    if (!hasValidBorder() || !settings.sectors) return;
    let x = border.left + 65,
        y = border.top + 65,
        letter = "ABCDE".split(""),
        w = (border.right - border.left - 130) / 5,
        h = (border.bottom - border.top - 130) / 5;
    if (w <= 0 || h <= 0) return;
    let jStart = Math.max(0, Math.floor((_viewMinX - x) / w));
    let jEnd = Math.min(4, Math.floor((_viewMaxX - x) / w));
    let iStart = Math.max(0, Math.floor((_viewMinY - y) / h));
    let iEnd = Math.min(4, Math.floor((_viewMaxY - y) / h));
    if (jStart > jEnd || iStart > iEnd) return;
    mainCtx.save();
    mainCtx.textAlign = "center";
    mainCtx.textBaseline = "middle";
    mainCtx.font = w * .6 + "px Russo One";
    mainCtx.fillStyle = "#1A1A1A";
    for (let j = jStart; j <= jEnd; j++)
        for (let i = iStart; i <= iEnd; i++)
            mainCtx.fillText(letter[j] + (i + 1), x + w * j + w / 2, y + h * i + h / 2);
    mainCtx.lineWidth = 100;
    mainCtx.strokeStyle = "#1A1A1A";
    mainCtx.beginPath();
    for (let j = jStart; j <= jEnd; j++)
        for (let i = iStart; i <= iEnd; i++)
            mainCtx.rect(x + w * j, y + h * i, w, h);
    mainCtx.stroke();
    mainCtx.restore();
}

function drawMinimap() {
    if (!config.hasConnection || !config.drawCells) return;
    if (!hasValidBorder() || !settings.showMinimap) return;
    mainCtx.save();
    let width = 200 * (border.width / border.height),
        height = 200 * (border.height / border.width),
        beginX = mainCanvas.width / camera.viewMult - width,
        beginY = mainCanvas.height / camera.viewMult - height;
    let bgW = Math.max(1, Math.round(width)),
        bgH = Math.max(1, Math.round(height)),
        bgKey = bgW + "|" + bgH + "|" + (settings.darkTheme ? 1 : 0);
    let sectorWidth = width / 5,
        sectorHeight = height / 5,
        sectorNameSize = Math.min(sectorWidth, sectorHeight) / 3;
    if (_minimapBgKey !== bgKey || !_minimapBgCanvas) {
        _minimapBgKey = bgKey;
        _minimapBgCanvas = new OffscreenCanvas(bgW, bgH);
        let bctx = _minimapBgCanvas.getContext("2d");
        bctx.fillStyle = "#000";
        bctx.globalAlpha = .4;
        bctx.fillRect(0, 0, bgW, bgH);
        bctx.globalAlpha = 1;
        let sectorNames = ["ABCDE", "12345"];
        bctx.fillStyle = settings.darkTheme ? "#666" : "#DDD";
        bctx.textBaseline = "middle";
        bctx.textAlign = "center";
        bctx.font = `${sectorNameSize}px Russo One`;
        for (let i = 0; i < 5; i++) {
            let x = sectorWidth / 2 + i * sectorWidth;
            for (let j = 0; j < 5; j++) {
                let y = sectorHeight / 2 + j * sectorHeight;
                bctx.fillText(`${sectorNames[0][i]}${sectorNames[1][j]}`, x, y);
            }
        }
    }
    mainCtx.drawImage(_minimapBgCanvas, beginX, beginY);
    let scaleX = width / border.width,
        scaleY = height / border.height,
        posX = beginX + (camera.x - border.left) * scaleX,
        posY = beginY + (camera.y - border.top) * scaleY;
    mainCtx.beginPath();
    if (cells.mine.length) {
        for (let i = 0; i < cells.mine.length; i++) {
            let cell = cells.byId.get(cells.mine[i]);
            if (cell) {
                mainCtx.fillStyle = settings.showColor ? cell.color : "#FFF";
                let x = beginX + (cell.x - border.left) * scaleX,
                    y = beginY + (cell.y - border.top) * scaleY;
                mainCtx.moveTo(x + cell.s * scaleX, y);
                mainCtx.arc(x, y, cell.s * scaleX, 0, PI_2);
            }
        }
    } else {
        mainCtx.fillStyle = "#FFF";
        mainCtx.arc(posX, posY, 5, 0, PI_2);
    }
    mainCtx.fill();
    let cell = cells.byId.get(cells.mine.find(id => cells.byId.has(id)));
    if (cell) {
        mainCtx.fillStyle = settings.darkTheme ? "#DDD" : "#222";
        mainCtx.font = `${sectorNameSize}px Ubuntu`;
        mainCtx.fillText(cell.name, posX, posY - 7 - sectorNameSize / 2);
    }
    mainCtx.restore();
}

function drawGame() {
    rafPending = false;
    if (renderPaused) return;
    let prevStamp = syncAppStamp;
    syncAppStamp = Date.now();
    let frameDt = Math.max(syncAppStamp - prevStamp, 1);
    stats.framesPerSecond += (1000 / frameDt - stats.framesPerSecond) / 10;

    let _now = syncAppStamp;
    let useGL = !!glRenderer;

    // Mode 3 background-only workerC: skip redraw if camera/border/settings unchanged
    if (!config.hasConnection && !config.drawCells && config.drawBackground) {
        let vz0 = stitchedMode ? stitchedZoom : (camera.z || 1);
        let vcx0 = stitchedMode ? stitchedCenterX : camera.x;
        let vcy0 = stitchedMode ? stitchedCenterY : camera.y;
        camera.zScale = 1 / Math.max(vz0, 0.00001);
        camera.x += (target.x - camera.x) / 6;
        camera.y += (target.y - camera.y) / 6;
        let bgKey = Math.round(camera.x * 2) + "," + Math.round(camera.y * 2) + "," + vz0.toFixed(5)
            + "," + border.left + "," + border.right + "," + border.top + "," + border.bottom
            + "," + (settings.darkTheme ? 1 : 0) + (settings.hideGrid ? 1 : 0) + (settings.mapBorders ? 1 : 0) + (settings.sectors ? 1 : 0)
            + "," + mainCanvas.width + "x" + mainCanvas.height;
        if (bgKey === _bgWorkerCacheKey) {
            scheduleDraw();
            return;
        }
        _bgWorkerCacheKey = bgKey;
    }

    if (config.hasConnection && config.drawCells) {
        cameraUpdate();
    } else if (stitchedMode) {
        camera.zScale = 1 / stitchedZoom;
        camera.x += (target.x - camera.x) / 6;
        camera.y += (target.y - camera.y) / 6;
    } else {
        camera.z += (target.z * camera.viewMult * mouse.z - camera.z) / 9;
        camera.zScale = 1 / camera.z;
        camera.x += (target.x - camera.x) / 20;
        camera.y += (target.y - camera.y) / 20;
    }

    // Viewport frustum bounds for culling
    let vz = stitchedMode ? stitchedZoom : (camera.z || 1);
    let vcx = stitchedMode ? stitchedCenterX : camera.x;
    let vcy = stitchedMode ? stitchedCenterY : camera.y;
    let vhw = (mainCanvas.width / 2) / Math.max(vz, 0.00001) + 60;
    let vhh = (mainCanvas.height / 2) / Math.max(vz, 0.00001) + 60;
    _viewMinX = vcx - vhw;
    _viewMaxX = vcx + vhw;
    _viewMinY = vcy - vhh;
    _viewMaxY = vcy + vhh;

    let renderedCount = 0;

    if (useGL) {
        glRenderer.beginFrame(
            vcx, vcy, vz,
            stitchedMode ? 0 : cameraOffsetX,
            stitchedMode ? 0 : cameraOffsetY,
            config.transparentBg,
            settings.darkTheme,
            config.drawBackground,
            settings.hideGrid
        );
        if (config.drawBackground && hasValidBorder()) {
            if (settings.mapBorders) glRenderer.drawBorders(border);
            if (settings.sectors) glRenderer.drawSectors(border, _viewMinX, _viewMaxX, _viewMinY, _viewMaxY);
        }

        if (config.drawCells) {
            _mineSet.clear();
            _nonFoodDraw.length = 0;
            for (let i = 0; i < cells.mine.length; i++) _mineSet.add(cells.mine[i]);
            let showColor = settings.showColor;
            let hideFood = settings.hideFood;
            let foodAlpha = settings.transparency ? 0.75 : 1.0;
            let _writeIdx = 0;
            let list = cells.list;
            for (let i = 0; i < list.length; i++) {
                let c = list[i];
                if (c.destroyed && _now > c.dead + 200) continue;
                if (_writeIdx !== i) list[_writeIdx] = c;
                _writeIdx++;

                if (c.food) {
                    if (c.destroyed || c.ox !== c.nx || c.oy !== c.ny || c.os !== c.ns) c.update(_now);
                    if (hideFood) continue;
                    let s = c.s;
                    if (c.x + s < _viewMinX || c.x - s > _viewMaxX || c.y + s < _viewMinY || c.y - s > _viewMaxY) continue;
                    let a = foodAlpha;
                    if (!settings.transparency) {
                        if (c.destroyed) a = Math.max(200 - _now + c.dead, 0) / 100;
                        else {
                            let bornAge = _now - c.born;
                            if (bornAge < 200) a = Math.min(bornAge, 200) / 100;
                        }
                    }
                    let rgb = showColor ? c.rgb : _defaultCellRgb;
                    glRenderer.pushCircle(c.x, c.y, s, 0, rgb[0], rgb[1], rgb[2], a, 0, 0, 0, 0);
                    renderedCount++;
                } else {
                    c.update(_now);
                    let s = c.s;
                    if (c.x + s < _viewMinX || c.x - s > _viewMaxX || c.y + s < _viewMinY || c.y - s > _viewMaxY) continue;
                    _nonFoodDraw.push(c);
                }
            }
            if (_writeIdx !== list.length) list.length = _writeIdx;

            // 1 GPU instanced draw call for ALL food pellets (even 10,000+!)
            glRenderer.flushCircleBatch();

            // Sort only visible non-food cells (typically 20-300 items, not 10,000!)
            if (_nonFoodDraw.length > 1) _nonFoodDraw.sort(cellSort);
            let customStroke = _strokeColorCacheIsValid ? _parseHexRgb(_strokeColorCacheKey) : null;
            for (let i = 0; i < _nonFoodDraw.length; i++) {
                let c = _nonFoodDraw[i];
                renderedCount++;
                let alpha = 1.0;
                if (settings.transparency) alpha = 0.75;
                else if (c.destroyed) alpha = Math.max(200 - _now + c.dead, 0) / 100;
                else {
                    let bornAge = _now - c.born;
                    if (bornAge < 200) alpha = Math.min(bornAge, 200) / 100;
                }
                let showBorder = settings.cellBorders && !c.ejected && c.s > 20;
                let lw = showBorder ? (c.jagged ? 12 : Math.max(~~(c.s / 50), 10)) : 0;
                let effS = showBorder ? (c.s - lw * 0.5 + 2) : c.s;
                let fillRgb = showColor ? c.rgb : _defaultCellRgb;
                let strokeRgb = customStroke || (showColor ? c.sRgb : _defaultCellSRgb);

                let skinBmp = null;
                if (settings.showSkins && c.skin && !c.jagged) {
                    let skin = loadedSkins[c.skin];
                    if (skin && skin.complete) {
                        if (skin.isGif && skin.frames && skin.frames.length) {
                            skinBmp = _pickGifFrameBitmap(c, skin, _now);
                        } else if (skin.bitmap) {
                            skinBmp = skin.bitmap;
                        }
                    }
                }
                if (skinBmp) {
                    glRenderer.flushCircleBatch();
                    let texKey = skinBmp._glKey || c.skin;
                    glRenderer.drawSkinCircle(skinBmp, texKey, c.x, c.y, effS, lw, fillRgb[0], fillRgb[1], fillRgb[2], strokeRgb[0], strokeRgb[1], strokeRgb[2], alpha);
                } else {
                    glRenderer.pushCircle(c.x, c.y, effS, lw, fillRgb[0], fillRgb[1], fillRgb[2], alpha, strokeRgb[0], strokeRgb[1], strokeRgb[2], c.jagged ? 1 : 0);
                }

                // Draw cell name / mass label if large enough on screen
                if (c.s >= 20 && !c.jagged && c.s * vz >= 12) {
                    let showMassNow = settings.showMass && (_mineSet.has(c.id) || !cells.mine.length);
                    if (c.name && settings.showNames) {
                        glRenderer.flushCircleBatch();
                        _drawTextGL(c.x, c.y, c.nameSize, c.drawNameSize, c.name, 0);
                        if (showMassNow) {
                            let massStr = (~~(c.s * c.s / 100)).toString();
                            let my = c.y + Math.max(c.s / 4.5, c.nameSize / 1.5);
                            _drawTextGL(c.x, my, c.nameSize / 2, c.drawNameSize / 2, massStr, 1);
                        }
                    } else if (showMassNow) {
                        glRenderer.flushCircleBatch();
                        let massStr = (~~(c.s * c.s / 100)).toString();
                        _drawTextGL(c.x, c.y, c.nameSize / 2, c.drawNameSize / 2, massStr, 1);
                    }
                }
            }
            if (stitchedMode && cells.mine.length > 0) {
                let ringRgb = _parseHexRgb(isActiveContainer ? ringColorActive : ringColorInactive);
                for (let i = 0; i < cells.mine.length; i++) {
                    let c = cells.byId.get(cells.mine[i]);
                    if (!c || c.food || c.ejected || c.s <= 20) continue;
                    let ringLw = c.s * 2 * (ringWidth / 100);
                    glRenderer.pushCircle(c.x, c.y, c.s, ringLw, 1, 1, 1, 1, ringRgb[0], ringRgb[1], ringRgb[2], 2);
                }
            }
            glRenderer.flushCircleBatch();

            if (config.drawUI) {
                _drawHudAndOverlaysGL(_now, renderedCount);
            }
        }
        cacheCleanup();
    } else {
        // Fallback Canvas 2D path (also free of O(N) Set/sort stalls!)
        mainCtx.save();
        if (config.transparentBg) {
            mainCtx.clearRect(0, 0, mainCanvas.width, mainCanvas.height);
        } else {
            mainCtx.fillStyle = settings.darkTheme ? "#111" : "#F2FBFF";
            mainCtx.fillRect(0, 0, mainCanvas.width, mainCanvas.height);
        }
        if (config.drawBackground) {
            if (!settings.hideGrid) drawGrid();
            toCamera(mainCtx);
            drawBorders();
            drawSectors();
            fromCamera(mainCtx);
        }
        if (config.drawCells) {
            _mineSet.clear();
            _nonFoodDraw.length = 0;
            for (let i = 0; i < cells.mine.length; i++) _mineSet.add(cells.mine[i]);
            for (let i = 0; i < _foodBatchColors.length; i++) {
                _foodBatches.get(_foodBatchColors[i]).length = 0;
            }
            let batchFood = !settings.hideFood && !settings.jellyPhysics;
            let _writeIdx = 0;
            let list = cells.list;
            for (let i = 0; i < list.length; i++) {
                let cell = list[i];
                if (cell.destroyed && _now > cell.dead + 200) continue;
                if (_writeIdx !== i) list[_writeIdx] = cell;
                _writeIdx++;
                if (cell.food) {
                    if (cell.destroyed || cell.ox !== cell.nx || cell.oy !== cell.ny || cell.os !== cell.ns) cell.update(_now);
                    if (settings.hideFood) continue;
                    let s = cell.s;
                    if (cell.x + s < _viewMinX || cell.x - s > _viewMaxX || cell.y + s < _viewMinY || cell.y - s > _viewMaxY) continue;
                    renderedCount++;
                    if (batchFood && !cell.destroyed && (_now - cell.born >= 200)) {
                        let fc = settings.showColor ? cell.color : Cell.prototype.color;
                        let arr = _foodBatches.get(fc);
                        if (!arr) { arr = []; _foodBatches.set(fc, arr); _foodBatchColors.push(fc); }
                        arr.push(cell.x, cell.y, s);
                        continue;
                    }
                    _nonFoodDraw.push(cell);
                } else {
                    cell.update(_now);
                    if (settings.jellyPhysics) { cell.updateNumPoints(); cell.movePoints(); }
                    let s = cell.s;
                    if (cell.x + s < _viewMinX || cell.x - s > _viewMaxX || cell.y + s < _viewMinY || cell.y - s > _viewMaxY) continue;
                    renderedCount++;
                    _nonFoodDraw.push(cell);
                }
            }
            if (_writeIdx !== list.length) list.length = _writeIdx;
            if (_nonFoodDraw.length > 1) _nonFoodDraw.sort(cellSort);

            toCamera(mainCtx);
            if (batchFood && _foodBatchColors.length > 0) {
                mainCtx.globalAlpha = settings.transparency ? .75 : 1;
                if (vz < 0.45) {
                    // Weak/no-GPU zoomed-out fast path: batched rects (zero arcs, zero bitmap resampling)
                    for (let cIdx = 0; cIdx < _foodBatchColors.length; cIdx++) {
                        let col = _foodBatchColors[cIdx];
                        let arr = _foodBatches.get(col);
                        if (!arr || arr.length === 0) continue;
                        mainCtx.fillStyle = col;
                        for (let k = 0; k < arr.length; k += 3) {
                            let fx = arr[k], fy = arr[k + 1], fr = arr[k + 2];
                            mainCtx.fillRect(fx - fr, fy - fr, fr * 2, fr * 2);
                        }
                    }
                } else {
                    for (let cIdx = 0; cIdx < _foodBatchColors.length; cIdx++) {
                        let col = _foodBatchColors[cIdx];
                        let arr = _foodBatches.get(col);
                        if (!arr || arr.length === 0) continue;
                        mainCtx.fillStyle = col;
                        mainCtx.beginPath();
                        for (let k = 0; k < arr.length; k += 3) {
                            let fx = arr[k], fy = arr[k + 1], fr = arr[k + 2];
                            mainCtx.moveTo(fx + fr, fy);
                            mainCtx.arc(fx, fy, fr, 0, PI_2, false);
                        }
                        mainCtx.fill();
                    }
                }
                mainCtx.globalAlpha = 1;
            }
            for (let i = 0; i < _nonFoodDraw.length; i++) _nonFoodDraw[i].draw(mainCtx);
            if (stitchedMode && cells.mine.length > 0) {
                mainCtx.globalAlpha = 1;
                mainCtx.strokeStyle = isActiveContainer ? ringColorActive : ringColorInactive;
                for (let i = 0; i < cells.mine.length; i++) {
                    let cell = cells.byId.get(cells.mine[i]);
                    if (!cell || cell.food || cell.ejected || cell.s <= 20) continue;
                    let ringLineWidth = cell.s * 2 * (ringWidth / 100);
                    mainCtx.lineWidth = ringLineWidth;
                    mainCtx.beginPath();
                    let ringRadius = cell.s - ringLineWidth / 2;
                    if (ringRadius < 0) ringRadius = 0;
                    mainCtx.arc(cell.x, cell.y, ringRadius, 0, PI_2, false);
                    mainCtx.stroke();
                }
            }
            fromCamera(mainCtx);

            if (config.drawUI) {
                mainCtx.scale(camera.viewMult, camera.viewMult);
                let height = 2;
                mainCtx.fillStyle = settings.darkTheme ? "#FFF" : "#000";
                mainCtx.textBaseline = "top";
                mainCtx.font = "30px Ubuntu";
                let pos = (settings.showPos && isConnected) ? `座標：(${~~camera.x}, ${~~camera.y})` : "";
                if (!isNaN(stats.score)) {
                    mainCtx.fillText(`分數：${stats.score}${pos ? " | " : ""}${pos}`, 2, height);
                } else if (pos) {
                    mainCtx.fillText(pos, 2, height);
                }
                if (!isNaN(stats.score) || pos) height += 30;
                mainCtx.font = "20px Ubuntu";
                let gameStatsText = `${~~stats.framesPerSecond} FPS`;
                if (!isNaN(stats.latency)) gameStatsText += ` | ${stats.latency}毫秒延遲`;
                let scaleTag = renderScale < 0.99 ? ` ${Math.round(renderScale * 100)}%` : "";
                gameStatsText += ` | ${renderedCount} 物件 [2D${scaleTag}]`;
                mainCtx.fillText(gameStatsText, 2, height);
                height += 24;
                if (stats.visible) mainCtx.drawImage(stats.canvas, 2, height);
                if (leaderboard.visible) mainCtx.drawImage(leaderboard.canvas, mainCanvas.width / camera.viewMult - 10 - leaderboard.canvas.width, 10);
                if (!settings.hideChat) {
                    if (chat.canvas && chat.canvas.width > 0 && chat.canvas.height > 0) {
                        mainCtx.globalAlpha = chatHistoryMode ? 1 : (isTyping ? 1 : Math.max(1000 - syncAppStamp + chat.waitUntil, 0) / 1000);
                        mainCtx.drawImage(chat.canvas, 10 / camera.viewMult, (mainCanvas.height - 55) / camera.viewMult - chat.canvas.height);
                        mainCtx.globalAlpha = 1;
                    }
                }
                drawMinimap();
            }
        }
        mainCtx.restore();
        cacheCleanup();
    }

    if (config.hasConnection) {
        let isDeadNow = cells.mine.length === 0 && mapCenterSet;
        let camKey = Math.round(camera.x * 2) + "," + Math.round(camera.y * 2) + "," + Math.round(camera.z * 1000)
            + "," + border.width + "," + border.height + "," + isConnected + "," + (isDeadNow ? 1 : 0);
        if (camKey !== _lastCamPostKey) {
            _lastCamPostKey = camKey;
            self.postMessage({
                cmd: "cameraUpdate",
                camera: { x: camera.x, y: camera.y, z: camera.z, zScale: camera.zScale, viewMult: camera.viewMult, targetZ: target.z },
                border: { left: border.left, top: border.top, right: border.right, bottom: border.bottom, width: border.width, height: border.height, centerX: border.centerX, centerY: border.centerY },
                isConnected: isConnected,
                isDead: isDeadNow
            });
        }
    }

    scheduleDraw();
}

const _hexRgbCache = new Map();
function _parseHexRgb(hex) {
    if (!hex) return [1, 1, 1];
    let hit = _hexRgbCache.get(hex);
    if (hit) return hit;
    try {
        let c = colorToBytes(hex.charAt(0) === "#" ? hex : "#" + hex);
        hit = [c.r / 255, c.g / 255, c.b / 255];
    } catch (e) {
        hit = [1, 1, 1];
    }
    _hexRgbCache.set(hex, hit);
    return hit;
}

function _pickGifFrameBitmap(cell, skin, now) {
    if (settings.gifFreezeFirst) {
        for (let f = 0; f < skin.frames.length; f++) {
            if (skin.frames[f]) { skin.frames[f]._glKey = cell.skin + "#" + f; return skin.frames[f]; }
        }
        return null;
    }
    if (cell._gifAcc == null) cell._gifAcc = 0;
    if (cell._gifLastT == null) cell._gifLastT = now;
    let realDt = now - cell._gifLastT;
    cell._gifLastT = now;
    cell._gifAcc += realDt * settings.gifSpeed;
    if (skin._durTotal == null) {
        let tot = 0;
        let ps = new Float32Array(skin.delays.length);
        for (let i = 0; i < skin.delays.length; i++) { tot += (skin.delays[i] || 100); ps[i] = tot; }
        skin._durTotal = tot > 0 ? tot : 100;
        skin._durPrefix = ps;
    }
    let acc = ((cell._gifAcc % skin._durTotal) + skin._durTotal) % skin._durTotal;
    let lo = 0, hi = skin._durPrefix.length - 1, idx = 0;
    while (lo <= hi) {
        let mid = (lo + hi) >> 1;
        if (skin._durPrefix[mid] < acc) lo = mid + 1;
        else { idx = mid; hi = mid - 1; }
    }
    let frameIdx = Math.min(idx, skin._durPrefix.length - 1) % skin.frames.length;
    let bmp = skin.frames[frameIdx] || skin.bitmap;
    if (bmp && !bmp._glKey) bmp._glKey = cell.skin + "#" + frameIdx;
    return bmp;
}

function _drawTextGL(x, y, size, drawSize, value, isMass) {
    let capped = Math.min(size, 144);
    if (isMass) {
        let cache = getMassCache(capped);
        cache.accessTime = syncAppStamp;
        let canvases = cache.canvases;
        let cs = drawSize / cache.size;
        let totalW = 0;
        for (let i = 0; i < value.length; i++) totalW += canvases[value[i]].width - 2 * cache.lineWidth;
        let curX = x - (totalW * 0.5) * cs;
        for (let i = 0; i < value.length; i++) {
            let ch = value[i];
            let item = canvases[ch];
            let w = item.width * cs;
            let h = item.height * cs;
            glRenderer.drawWorldTexture(item.canvas, "m|" + cache.size + "|" + ch, 1, curX, y - h * 0.5, w, h, 1);
            curX += (item.width - 2 * cache.lineWidth) * cs;
        }
    } else {
        let cache = getNameCache(value, capped);
        cache.accessTime = syncAppStamp;
        let cs = drawSize / cache.size;
        let w = cache.width * cs;
        let h = cache.height * cs;
        glRenderer.drawWorldTexture(cache.canvas, "n|" + cache.size + "|" + value, 1, x - w * 0.5, y - h * 0.5, w, h, 1);
    }
}

function _drawHudAndOverlaysGL(now, renderedCount) {
    let vm = camera.viewMult || 1;
    let yOff = 2;
    // Throttle top-left HUD text rasterization to ~10 Hz
    if (!_hudCanvas) {
        _hudCanvas = new OffscreenCanvas(480, 72);
        _hudCtx = _hudCanvas.getContext("2d");
    }
    if (now - _lastHudAt >= 100 || _hudGen === 0) {
        _lastHudAt = now;
        _hudGen++;
        let hctx = _hudCtx;
        let pos = (settings.showPos && isConnected) ? `座標：(${~~camera.x}, ${~~camera.y})` : "";
        let line1 = "";
        if (!isNaN(stats.score)) line1 = `分數：${stats.score}${pos ? " | " : ""}${pos}`;
        else if (pos) line1 = pos;
        let line2 = `${~~stats.framesPerSecond} FPS`;
        if (!isNaN(stats.latency)) line2 += ` | ${stats.latency}毫秒延遲`;
        let scaleTag = renderScale < 0.99 ? ` ${Math.round(renderScale * 100)}%` : "";
        line2 += ` | ${renderedCount} 物件 [WebGL2${scaleTag}]`;
        let ch = line1 ? 60 : 30;
        hctx.font = "28px Ubuntu";
        let w1 = line1 ? hctx.measureText(line1).width : 0;
        hctx.font = "19px Ubuntu";
        let w2 = hctx.measureText(line2).width;
        let cw = Math.max(480, Math.ceil(Math.max(w1, w2)) + 16);
        if (_hudCanvas.width !== cw || _hudCanvas.height !== ch) {
            _hudCanvas.width = cw;
            _hudCanvas.height = ch;
        } else {
            hctx.clearRect(0, 0, cw, ch);
        }
        hctx.fillStyle = settings.darkTheme ? "#FFF" : "#000";
        hctx.textBaseline = "top";
        let cy = 2;
        if (line1) {
            hctx.font = "28px Ubuntu";
            hctx.fillText(line1, 2, cy);
            cy += 30;
        }
        hctx.font = "19px Ubuntu";
        hctx.fillText(line2, 2, cy);
    }
    glRenderer.drawScreenTexture(_hudCanvas, "hud", _hudGen, 2 * vm, 2 * vm, _hudCanvas.width * vm, _hudCanvas.height * vm, 1);
    yOff += _hudCanvas.height;

    if (stats.visible && stats.canvas.width > 0 && stats.canvas.height > 0) {
        glRenderer.drawScreenTexture(stats.canvas, "stats", _statsGen, 2 * vm, yOff * vm, stats.canvas.width * vm, stats.canvas.height * vm, 1);
    }
    if (leaderboard.visible && leaderboard.canvas.width > 0 && leaderboard.canvas.height > 0) {
        let lw = leaderboard.canvas.width * vm;
        let lh = leaderboard.canvas.height * vm;
        glRenderer.drawScreenTexture(leaderboard.canvas, "lb", _lbGen, mainCanvas.width - 10 * vm - lw, 10 * vm, lw, lh, 1);
    }
    if (!settings.hideChat && chat.canvas && chat.canvas.width > 0 && chat.canvas.height > 0) {
        let alpha = chatHistoryMode ? 1 : (isTyping ? 1 : Math.max(1000 - now + chat.waitUntil, 0) / 1000);
        if (alpha > 0.01) {
            let cw = chat.canvas.width * vm;
            let ch = chat.canvas.height * vm;
            glRenderer.drawScreenTexture(chat.canvas, "chat", _chatGen, 10, mainCanvas.height - 55 - ch, cw, ch, alpha);
        }
    }
    if (config.hasConnection && config.drawCells && hasValidBorder() && settings.showMinimap) {
        let width = 200 * (border.width / border.height);
        let height = 200 * (border.height / border.width);
        let bgW = Math.max(1, Math.round(width));
        let bgH = Math.max(1, Math.round(height));
        if (!_minimapDynCanvas || _minimapDynCanvas.width !== bgW || _minimapDynCanvas.height !== bgH) {
            _minimapDynCanvas = new OffscreenCanvas(bgW, bgH);
            _minimapDynCtx = _minimapDynCanvas.getContext("2d");
            _minimapFrame = 0;
        }
        if ((_minimapFrame++ % 3) === 0) {
            _minimapDynGen++;
            let bgKey = bgW + "|" + bgH + "|" + (settings.darkTheme ? 1 : 0);
            if (_minimapBgKey !== bgKey || !_minimapBgCanvas) {
                _minimapBgKey = bgKey;
                _minimapBgCanvas = new OffscreenCanvas(bgW, bgH);
                let bctx = _minimapBgCanvas.getContext("2d");
                bctx.fillStyle = "#000";
                bctx.globalAlpha = 0.4;
                bctx.fillRect(0, 0, bgW, bgH);
                bctx.globalAlpha = 1;
                let sectorNames = ["ABCDE", "12345"];
                let sw = width / 5, sh = height / 5, sz = Math.min(sw, sh) / 3;
                bctx.fillStyle = settings.darkTheme ? "#666" : "#DDD";
                bctx.textBaseline = "middle";
                bctx.textAlign = "center";
                bctx.font = `${sz}px Russo One`;
                for (let i = 0; i < 5; i++)
                    for (let j = 0; j < 5; j++)
                        bctx.fillText(`${sectorNames[0][i]}${sectorNames[1][j]}`, sw / 2 + i * sw, sh / 2 + j * sh);
            }
            let mctx = _minimapDynCtx;
            mctx.clearRect(0, 0, bgW, bgH);
            mctx.drawImage(_minimapBgCanvas, 0, 0);
            let scaleX = width / border.width, scaleY = height / border.height;
            let posX = (camera.x - border.left) * scaleX, posY = (camera.y - border.top) * scaleY;
            mctx.beginPath();
            if (cells.mine.length) {
                for (let i = 0; i < cells.mine.length; i++) {
                    let cell = cells.byId.get(cells.mine[i]);
                    if (cell) {
                        mctx.fillStyle = settings.showColor ? cell.color : "#FFF";
                        let x = (cell.x - border.left) * scaleX, y = (cell.y - border.top) * scaleY;
                        mctx.moveTo(x + Math.max(3, cell.s * scaleX), y);
                        mctx.arc(x, y, Math.max(3, cell.s * scaleX), 0, PI_2);
                    }
                }
            } else {
                mctx.fillStyle = "#FFF";
                mctx.arc(posX, posY, 4, 0, PI_2);
            }
            mctx.fill();
            let firstCell = cells.byId.get(cells.mine.find(id => cells.byId.has(id)));
            if (firstCell && firstCell.name) {
                let sz = Math.min(width / 5, height / 5) / 3;
                mctx.fillStyle = settings.darkTheme ? "#DDD" : "#222";
                mctx.textBaseline = "middle";
                mctx.textAlign = "center";
                mctx.font = `${sz}px Ubuntu`;
                mctx.fillText(firstCell.name, posX, posY - 8 - sz / 2);
            }
        }
        let mw = bgW * vm, mh = bgH * vm;
        glRenderer.drawScreenTexture(_minimapDynCanvas, "minimap", _minimapDynGen, mainCanvas.width - mw, mainCanvas.height - mh, mw, mh, 1);
    }
}

function cellSort(a, b) {
    return a.s === b.s ? a.id - b.id : a.s - b.s;
}

function cameraUpdate() {
    let myCells = [];
    for (let i = 0; i < cells.mine.length; i++) {
        let cell = cells.byId.get(cells.mine[i]);
        if (cell) myCells.push(cell);
    }
    if (myCells.length > 0) {
        _wasAlive = true;
        let x = 0, y = 0, s = 0, score = 0, len = myCells.length;
        for (let i = 0; i < len; i++) {
            let cell = myCells[i];
            score += ~~(cell.ns * cell.ns / 100);
            x += cell.x;
            y += cell.y;
            s += cell.s;
        }
        target.x = x / len;
        target.y = y / len;
        if (!manualZoom) {
            target.z = Math.pow(Math.min(64 / s, 1), .4) * 0.6;
        }
        camera.x = (target.x + camera.x) / 2;
        camera.y = (target.y + camera.y) / 2;
        stats.score = score;
        stats.maxScore = Math.max(stats.maxScore, score);
    } else {
        stats.score = NaN;
        stats.maxScore = 0;
        // 剛死亡的那一幀才把 target 鎖回當前相機位置，避免觀戰模式收到的 target.x/y/z 每幀被覆蓋
        if (_wasAlive) {
            _wasAlive = false;
            target.x = camera.x;
            target.y = camera.y;
            target.z = 1;
        }
        camera.x += (target.x - camera.x) / 20;
        camera.y += (target.y - camera.y) / 20;
    }
    if (stitchedMode) {
        camera.zScale = 1 / stitchedZoom;
    } else {
        camera.z += (target.z * camera.viewMult * mouse.z - camera.z) / 9;
        camera.zScale = 1 / camera.z;
    }
}

class Cell {
    constructor(id, x, y, s, name, color, skin, flags) {
        this.destroyed = 0;
        this.diedBy = 0;
        this.nameSize = 0;
        this.drawNameSize = 0;
        this.updated = null;
        this.dead = null;
        this.id = id;
        this.x = this.nx = this.ox = x;
        this.y = this.ny = this.oy = y;
        this.s = this.ns = this.os = s;
        this.setColor(color);
        this.setName(name);
        this.setSkin(skin);
        this.jagged = flags & 0x01 || flags & 0x10;
        this.ejected = !!(flags & 0x20);
        this.food = !!(flags & 0x80);
        this.born = syncUpdStamp;
        this.points = [];
        this.pointsVel = [];
    }
    destroy(killerId) {
        cells.byId.delete(this.id);
        if (swapPopValue(cells.mine, this.id) && !cells.mine.length) {
            self.postMessage({ cmd: "dead" });
        }
        this.destroyed = 1;
        this.dead = syncUpdStamp;
        if (killerId && !this.diedBy) this.diedBy = killerId;
        if (renderPaused) swapPopValue(cells.list, this);
    }
    update(relativeTime) {
        let dt = (relativeTime - this.updated) / 120,
            prevFrameSize = this.s,
            diedBy;
        dt = Math.max(Math.min(dt, 1), 0);
        // 移除原先的 cells.list.remove(this) — 批次清理在 drawGame 結束時執行（O(n) 取代 O(n²)）
        if (this.diedBy && (diedBy = cells.byId.get(this.diedBy))) {
            this.nx = diedBy.x;
            this.ny = diedBy.y;
        }
        this.x = this.ox + (this.nx - this.ox) * dt;
        this.y = this.oy + (this.ny - this.oy) * dt;
        this.s = this.os + (this.ns - this.os) * dt;
        this.nameSize = ~~(~~(Math.max(~~(.3 * this.ns), 24)) / 3) * 3;
        this.drawNameSize = ~~(~~(Math.max(~~(.3 * this.s), 24)) / 3) * 3;
        if (settings.jellyPhysics && this.points.length) {
            let ratio = this.s / prevFrameSize;
            if (this.ns != this.os && ratio != 1)
                for (let i = 0; i < this.points.length; i++) this.points[i].rl *= ratio;
        }
    }
    updateNumPoints() {
        let numPoints = Math.min(Math.max(this.s * camera.z | 0, CELL_POINTS_MIN), CELL_POINTS_MAX);
        if (this.jagged) numPoints = Math.floor(this.s);
        while (this.points.length > numPoints) {
            let i = Math.random() * this.points.length | 0;
            this.points.splice(i, 1);
            this.pointsVel.splice(i, 1);
        }
        if (this.points.length === 0 && numPoints !== 0) {
            this.points.push({
                x: this.x, y: this.y, rl: this.s, parent: this,
            });
            this.pointsVel.push(Math.random() - .5);
        }
        while (this.points.length < numPoints) {
            let i = Math.random() * this.points.length | 0,
                point = this.points[i],
                vel = this.pointsVel[i];
            this.points.splice(i, 0, { x: point.x, y: point.y, rl: point.rl, parent: this });
            this.pointsVel.splice(i, 0, vel);
        }
    }
    movePoints() {
        let pointsVel = this.pointsVel.slice();
        for (let i = 0; i < this.points.length; ++i) {
            let prevVel = pointsVel[(i - 1 + this.points.length) % this.points.length],
                nextVel = pointsVel[(i + 1) % this.points.length],
                newVel = Math.max(Math.min((this.pointsVel[i] + Math.random() - .5) * .7, 10), -10);
            this.pointsVel[i] = (prevVel + nextVel + 8 * newVel) / 10;
        }
        for (let i = 0; i < this.points.length; ++i) {
            let curP = this.points[i],
                prevRl = this.points[(i - 1 + this.points.length) % this.points.length].rl,
                nextRl = this.points[(i + 1) % this.points.length].rl,
                curRl = curP.rl,
                affected = false;
            if (!affected && (curP.x < border.left || curP.y < border.top || curP.x > border.right || curP.y > border.bottom)) affected = true;
            if (affected) this.pointsVel[i] = Math.min(this.pointsVel[i], 0) - 1;
            curRl += this.pointsVel[i];
            curRl = Math.max(curRl, 0);
            curRl = (9 * curRl + this.s) / 10;
            curP.rl = (prevRl + nextRl + 8 * curRl) / 10;
            let angle = 2 * Math.PI * i / this.points.length,
                rl = curP.rl;
            if (this.jagged && i % 2 === 0) rl += 5;
            curP.x = this.x + Math.cos(angle) * rl;
            curP.y = this.y + Math.sin(angle) * rl;
        }
    }
    setName(value) {
        // 永遠從 name 中解析 {skin} 前綴（vanilla v4 server 通常不送 0x04 updSkin flag，
        // 而是靠 {skin}name 透傳字串讓客戶端自己解 skin）。
        // 舊版只在 this.skin == null 時解析 → 既有 cell 換皮時 skin 不刷新 + 顯示名稱殘留 {doge}。
        if (value == null) { this.name = value; return; }
        let nameSkin = /\{([\s\S]*?)\}/.exec(value);
        if (nameSkin != null) {
            this.name = value.replace(nameSkin[0], "").trim();
            let newSkin = nameSkin[1];
            // 與目前 skin 不同才 setSkin，避免重複 fetch 同一張 + 重置 loadedSkins bitmap
            if (newSkin !== this.skin) this.setSkin(newSkin);
        } else {
            // name 中沒有 {skin} 前綴 → 純名稱，不清既有 skin（server 可能只送 name 不送 skin）
            this.name = value;
        }
    }
    setSkin(value) {
        value = (value !== null && value !== undefined) ? String(value) : value;
        if (value && value[0] === "%") value = value.slice(1);
        this.skin = value || this.skin;
        if (this.skin == null || loadedSkins[this.skin]) return;
        let skinName = this.skin;
        let isLocalBot = skinName.startsWith("/bot-skins/");
        let isUrl = /^https?:\/\/.+/i.test(skinName) || /^data:image\//i.test(skinName);
        let proxyUrl;
        if (isLocalBot) {
            proxyUrl = "/bot-skins/" + encodeURIComponent(skinName.slice("/bot-skins/".length));
        } else if (isUrl) {
            proxyUrl = "/skin-fetch?url=" + encodeURIComponent(skinName);
        } else {
            let cleanName = skinName.replace(/\.png$/i, "");
            proxyUrl = "" + SKIN_URL + encodeURIComponent(cleanName) + ".png";
        }
        if ((isUrl || isLocalBot) && /\.gif(\?|$)/i.test(skinName)) {
            loadedSkins[skinName] = { complete: false, isGif: true, frames: [], delays: [], width: 0, height: 0, bitmap: null };
            enqueueSkinFetch(function (done) {
                fetch(proxyUrl)
                    .then(function (resp) {
                        if (!resp.ok) throw new Error("fetch-failed");
                        return resp.arrayBuffer();
                    })
                    .then(function (buf) {
                        if (!gifuct || !gifuct.parseGIF) throw new Error("gifuct-unavailable");
                        let parsed = gifuct.parseGIF(buf);
                        let canvasW = (parsed.lsd && parsed.lsd.width) || 0;
                        let canvasH = (parsed.lsd && parsed.lsd.height) || 0;
                        if (!canvasW || !canvasH) throw new Error("no-lsd");
                        let rawFrames = gifuct.decompressFrames(parsed, true);
                        if (!rawFrames || !rawFrames.length) throw new Error("no-frames");
                        let frames = [];
                        let delays = [];
                        let prevCanvas = null;
                        function copyImageData(src) {
                            let dst = new Uint8ClampedArray(src.data.length);
                            dst.set(src.data);
                            return new ImageData(dst, src.width, src.height);
                        }
                        let chain = Promise.resolve();
                        rawFrames.forEach(function (f) {
                            chain = chain.then(function () {
                                let cur;
                                if (prevCanvas == null) {
                                    cur = new ImageData(canvasW, canvasH);
                                } else {
                                    if (f.disposalType === 2 || f.disposalType === 3) {
                                        cur = new ImageData(canvasW, canvasH);
                                    } else {
                                        cur = copyImageData(prevCanvas);
                                    }
                                }
                                if (f.patch && f.dims) {
                                    let patchData = new Uint8ClampedArray(f.patch);
                                    let pw = f.dims.width, ph = f.dims.height;
                                    let px = f.dims.left, py = f.dims.top;
                                    if (px + pw > canvasW) pw = canvasW - px;
                                    if (py + ph > canvasH) ph = canvasH - py;
                                    if (px < 0) { patchData = patchData.subarray(-px * 4); px = 0; }
                                    for (let y = 0; y < ph; y++) {
                                        let srcOff = (y * (f.dims.width)) * 4;
                                        let dstOff = ((py + y) * canvasW + px) * 4;
                                        if (patchData.length >= srcOff + pw * 4 && cur.data.length >= dstOff + pw * 4) {
                                            for (let x = 0; x < pw * 4; x++) {
                                                cur.data[dstOff + x] = patchData[srcOff + x];
                                            }
                                        }
                                    }
                                }
                                return createImageBitmap(cur).then(function (bmp) {
                                    frames.push(bmp);
                                    delays.push(f.delay && f.delay > 0 ? f.delay : 100);
                                    if (f.disposalType !== 2 && f.disposalType !== 3) {
                                        prevCanvas = cur;
                                    } else {
                                        prevCanvas = null;
                                    }
                                });
                            });
                        });
                        return chain.then(function () {
                            let firstFrame = frames.length ? frames[0] : null;
                            let circleFrames = glRenderer ? null : frames.map(makeCircularSkin);
                            loadedSkins[skinName] = {
                                complete: true, isGif: true,
                                frames: frames, circleFrames: circleFrames, delays: delays,
                                width: canvasW, height: canvasH, bitmap: firstFrame,
                                circleCanvas: (circleFrames && circleFrames.length) ? circleFrames[0] : null
                            };
                            _skinLruTouch(skinName, loadedSkins[skinName]);
                        });
                    })
                    .catch(function (err) {
                        _warnOnceSkin("[skin] GIF load failed", skinName, proxyUrl, err);
                        loadedSkins[skinName] = { complete: false, failed: true };
                    })
                    .then(done, done);
            });
        } else if (isUrl) {
            loadedSkins[skinName] = { complete: false, isGif: false, width: 0, height: 0, bitmap: null, circleCanvas: null };
            enqueueSkinFetch(function (done) {
                fetch(proxyUrl)
                    .then(function (resp) {
                        if (!resp.ok) throw new Error("HTTP " + resp.status);
                        return resp.blob();
                    })
                    .then(function (blob) { return createImageBitmap(blob); })
                    .then(function (bmp) {
                        loadedSkins[skinName] = { complete: true, isGif: false, width: bmp.width, height: bmp.height, bitmap: bmp, circleCanvas: glRenderer ? null : makeCircularSkin(bmp) };
                        _skinLruTouch(skinName, loadedSkins[skinName]);
                    })
                    .catch(function (err) {
                        _warnOnceSkin("[skin] URL load failed", skinName, proxyUrl, err);
                        loadedSkins[skinName] = { complete: false, failed: true };
                    })
                    .then(done, done);
            });
        } else {
            loadedSkins[skinName] = { complete: false, isGif: false, width: 0, height: 0, bitmap: null, circleCanvas: null };
            enqueueSkinFetch(function (done) {
                fetch(proxyUrl)
                    .then(function (resp) {
                        if (!resp.ok) throw new Error("HTTP " + resp.status);
                        return resp.blob();
                    })
                    .then(function (blob) { return createImageBitmap(blob); })
                    .then(function (bmp) {
                        loadedSkins[skinName] = { complete: true, isGif: false, width: bmp.width, height: bmp.height, bitmap: bmp, circleCanvas: glRenderer ? null : makeCircularSkin(bmp) };
                        _skinLruTouch(skinName, loadedSkins[skinName]);
                    })
                    .catch(function (err) {
                        _warnOnceSkin("[skin] local PNG missing", skinName, proxyUrl, err);
                        loadedSkins[skinName] = { complete: false, failed: true };
                    })
                    .then(done, done);
            });
        }
    }
    setColor(value) {
        if (!value) return;
        this.color = value;
        this.sColor = darkenColor(value);
        this.rgb = _parseHexRgb(this.color);
        this.sRgb = _parseHexRgb(this.sColor);
    }
    draw(ctx) {
        this.drawShape(ctx);
        this.drawText(ctx);
    }
    drawShape(ctx) {
        if (settings.hideFood && this.food) return;
        let alpha = 1;
        if (settings.transparency) alpha = .75;
        else if (this.destroyed) alpha = Math.max(200 - syncAppStamp + this.dead, 0) / 100;
        else {
            let bornAge = syncAppStamp - this.born;
            if (bornAge < 200) alpha = Math.min(bornAge, 200) / 100;
        }
        let showCellBorder = settings.cellBorders && !this.food && !this.ejected && 20 < this.s;
        let origS = this.s;
        let lw = this.jagged ? 12 : Math.max(~~(this.s / 50), 10);
        if (showCellBorder) this.s -= lw / 2 - 2;

        let skinBitmap = null;
        let skinCircle = null;
        if (settings.showSkins && this.skin) {
            let skin = loadedSkins[this.skin];
            if (skin && skin.complete) {
                if (skin.isGif && skin.frames && skin.frames.length) {
                    if (settings.gifFreezeFirst) {
                        for (let f = 0; f < skin.frames.length; f++) {
                            if (skin.frames[f]) {
                                skinBitmap = skin.frames[f];
                                skinCircle = skin.circleFrames ? skin.circleFrames[f] : null;
                                break;
                            }
                        }
                    } else {
                        let now = syncAppStamp;
                        if (this._gifAcc == null) this._gifAcc = 0;
                        if (this._gifLastT == null) this._gifLastT = now;
                        let realDt = now - this._gifLastT;
                        this._gifLastT = now;
                        this._gifAcc += realDt * settings.gifSpeed;
                        if (skin._durTotal == null) {
                            let tot = 0;
                            let ps = new Float32Array(skin.delays.length);
                            for (let i = 0; i < skin.delays.length; i++) {
                                tot += (skin.delays[i] || 100);
                                ps[i] = tot;
                            }
                            skin._durTotal = tot > 0 ? tot : 100;
                            skin._durPrefix = ps;
                        }
                        let total = skin._durTotal;
                        let acc = ((this._gifAcc % total) + total) % total;
                        let lo = 0, hi = skin._durPrefix.length - 1, idx = 0;
                        while (lo <= hi) {
                            let mid = (lo + hi) >> 1;
                            if (skin._durPrefix[mid] < acc) lo = mid + 1;
                            else { idx = mid; hi = mid - 1; }
                        }
                        if (idx >= skin._durPrefix.length) idx = skin._durPrefix.length - 1;
                        let frameIdx = idx % skin.frames.length;
                        skinBitmap = skin.frames[frameIdx] || skin.bitmap;
                        skinCircle = (skin.circleFrames && skin.circleFrames[frameIdx]) || skin.circleCanvas;
                    }
                } else if (skin.bitmap) {
                    skinBitmap = skin.bitmap;
                    skinCircle = skin.circleCanvas;
                }
            }
        }

        if (alpha !== 1) ctx.globalAlpha = alpha;
        if (!settings.jellyPhysics && !this.jagged && skinCircle) {
            ctx.fillStyle = settings.showColor ? this.color : Cell.prototype.color;
            ctx.beginPath();
            ctx.arc(this.x, this.y, this.s, 0, PI_2, false);
            ctx.fill();
            ctx.drawImage(skinCircle, this.x - this.s, this.y - this.s, this.s * 2, this.s * 2);
            if (showCellBorder) {
                ctx.strokeStyle = _strokeColorCacheIsValid ? _strokeColorCacheKey : settings.showColor ? this.sColor : Cell.prototype.sColor;
                ctx.lineWidth = lw;
                ctx.beginPath();
                ctx.arc(this.x, this.y, this.s, 0, PI_2, false);
                ctx.stroke();
            }
            if (alpha !== 1) ctx.globalAlpha = 1;
            this.s = origS;
            return;
        }

        ctx.fillStyle = settings.showColor ? this.color : Cell.prototype.color;
        ctx.strokeStyle = _strokeColorCacheIsValid ? _strokeColorCacheKey : settings.showColor ? this.sColor : Cell.prototype.sColor;
        ctx.lineWidth = lw;
        ctx.beginPath();
        if (settings.jellyPhysics && this.points.length) {
            let point = this.points[0];
            ctx.moveTo(point.x, point.y);
            for (let i = 0; i < this.points.length; i++) ctx.lineTo(this.points[i].x, this.points[i].y);
        } else if (this.jagged) {
            ctx.lineJoin = "miter";
            let points = Math.max(32, Math.min(72, Math.floor(this.s * 0.5) & ~1));
            let tbl = getJaggedUnit(points);
            let rOut = this.s + 3;
            let rIn = this.s - 3;
            ctx.moveTo(this.x, this.y + rOut);
            for (let i = 1; i < points; i++) {
                let dist = (i & 1) === 0 ? rOut : rIn;
                ctx.lineTo(this.x + dist * tbl[i * 2], this.y + dist * tbl[i * 2 + 1]);
            }
        } else ctx.arc(this.x, this.y, this.s, 0, PI_2, false);
        ctx.closePath();

        if (skinBitmap) {
            ctx.fill();
            ctx.save();
            ctx.clip();
            let sScaled = this.s + (settings.jellyPhysics ? 3 : 0);
            ctx.drawImage(skinBitmap, this.x - sScaled, this.y - sScaled, sScaled * 2, sScaled * 2);
            ctx.restore();
            if (showCellBorder) ctx.stroke();
        } else {
            if (showCellBorder) ctx.stroke();
            ctx.fill();
        }
        if (alpha !== 1) ctx.globalAlpha = 1;
        this.s = origS;
    }
    drawText(ctx) {
        let vz = stitchedMode ? stitchedZoom : (camera.z || 1);
        if (this.s < 20 || this.jagged || this.s * vz < 14) return;
        if (settings.showMass && (_mineSet.has(this.id) || !cells.mine.length) && !this.food) {
            let mass = (~~(this.s * this.s / 100)).toString();
            if (this.name && settings.showNames) {
                drawText(ctx, 0, this.x, this.y, this.nameSize, this.drawNameSize, this.name);
                let y = this.y + Math.max(this.s / 4.5, this.nameSize / 1.5);
                drawText(ctx, 1, this.x, y, this.nameSize / 2, this.drawNameSize / 2, mass);
            } else drawText(ctx, 1, this.x, this.y, this.nameSize / 2, this.drawNameSize / 2, mass);
        } else if (this.name && settings.showNames) drawText(ctx, 0, this.x, this.y, this.nameSize, this.drawNameSize, this.name);
    }
}

Cell.prototype.color = "#FFF";
Cell.prototype.sColor = "#FFF";

function cacheCleanup() {
    // 節流：每 30 幀才清一次（原為每幀遍歷，熱點）
    cacheCleanupTick++;
    if (cacheCleanupTick < 30) return;
    cacheCleanupTick = 0;
    let now = syncAppStamp;
    for (let i in cachedNames) {
        let has = false;
        for (let j in cachedNames[i]) {
            if (now - cachedNames[i][j].accessTime >= 5000) {
                delete cachedNames[i][j];
            } else {
                has = true;
            }
        }
        if (!has) delete cachedNames[i];   // 真正空了才刪（原 `=== {}` 永遠 false 為 bug）
    }
    for (let i in cachedMass)
        if (now - cachedMass[i].accessTime >= 5000) delete cachedMass[i];
    // cachedNames 總數上限：避免萬名玩家場景快取爆量
    let keys = Object.keys(cachedNames);
    if (keys.length > CACHED_NAMES_MAX) {
        // 依 accessTime 由舊到新排序，刪掉最舊 1/4
        keys.sort(function (a, b) {
            let ta = 0, tb = 0;
            for (let j in cachedNames[a]) ta = Math.max(ta, cachedNames[a][j].accessTime);
            for (let j in cachedNames[b]) tb = Math.max(tb, cachedNames[b][j].accessTime);
            return ta - tb;
        });
        let toRemove = keys.length - (CACHED_NAMES_MAX >> 1);
        for (let k = 0; k < toRemove; k++) delete cachedNames[keys[k]];
    }
}

function drawTextOnto(canvas, ctx, text, size) {
    ctx.font = `${size}px Ubuntu`;
    ctx.lineWidth = settings.showTextOutline ? Math.max(~~(size / 10), 2) : 2;
    canvas.width = ctx.measureText(text).width + 2 * ctx.lineWidth;
    canvas.height = 4 * size;
    ctx.font = `${size}px Ubuntu`;
    ctx.lineWidth = settings.showTextOutline ? Math.max(~~(size / 10), 2) : 2;
    ctx.textBaseline = "middle";
    ctx.textAlign = "center";
    ctx.fillStyle = "#" + (!nameColorValue ? "FFF" : nameColorValue);
    ctx.strokeStyle = "#000";
    ctx.translate(canvas.width / 2, 2 * size);
    (ctx.lineWidth !== 1) && ctx.strokeText(text, 0, 0);
    ctx.fillText(text, 0, 0);
}

function drawRaw(ctx, x, y, text, drawSize) {
    ctx.font = `${drawSize}px Ubuntu`;
    ctx.textBaseline = "middle";
    ctx.textAlign = "center";
    ctx.lineWidth = settings.showTextOutline ? Math.max(~~(drawSize / 10), 2) : 2;
    ctx.fillStyle = "#FFF";
    ctx.strokeStyle = "#000";
    if (ctx.lineWidth !== 1) ctx.strokeText(text, x, y);
    ctx.fillText(text, x, y);
    ctx.restore();
}

function newNameCache(value, size) {
    let canvas = new OffscreenCanvas(1, 1),
        ctx = canvas.getContext("2d");
    drawTextOnto(canvas, ctx, value, size);
    cachedNames[value] = cachedNames[value] || {};
    cachedNames[value][size] = {
        width: canvas.width,
        height: canvas.height,
        canvas: canvas,
        value: value,
        size: size,
        accessTime: syncAppStamp
    };
    return cachedNames[value][size];
}

function newMassCache(size) {
    let canvases = {
        "0": {}, "1": {}, "2": {}, "3": {}, "4": {},
        "5": {}, "6": {}, "7": {}, "8": {}, "9": {}
    };
    for (let value in canvases) {
        let canvas = canvases[value].canvas = new OffscreenCanvas(1, 1),
            ctx = canvas.getContext("2d");
        drawTextOnto(canvas, ctx, value, size);
        canvases[value].canvas = canvas;
        canvases[value].width = canvas.width;
        canvases[value].height = canvas.height;
    }
    cachedMass[size] = {
        canvases: canvases,
        size: size,
        lineWidth: settings.showTextOutline ? Math.max(~~(size / 10), 2) : 2,
        accessTime: syncAppStamp
    };
    return cachedMass[size];
}

function toleranceTest(a, b, tolerance) {
    return (a - tolerance) <= b && b <= (a + tolerance);
}

function getNameCache(value, size) {
    if (!cachedNames[value]) return newNameCache(value, size);
    let sizes = Object.keys(cachedNames[value]);
    for (let i = 0, l = sizes.length; i < l; i++)
        if (toleranceTest(size, sizes[i], size / 4)) return cachedNames[value][sizes[i]];
    return newNameCache(value, size);
}

function getMassCache(size) {
    let sizes = Object.keys(cachedMass);
    for (let i = 0, l = sizes.length; i < l; i++)
        if (toleranceTest(size, sizes[i], size / 4)) return cachedMass[sizes[i]];
    return newMassCache(size);
}

function drawText(ctx, isMass, x, y, size, drawSize, value) {
    ctx.save();
    if (size > 500) return drawRaw(ctx, x, y, value, drawSize);
    ctx.imageSmoothingQuality = "low";
    if (isMass) {
        let cache = getMassCache(size);
        cache.accessTime = syncAppStamp;
        let canvases = cache.canvases,
            correctionScale = drawSize / cache.size,
            width = 0;
        for (let i = 0; i < value.length; i++) width += canvases[value[i]].width - 2 * cache.lineWidth;
        ctx.scale(correctionScale, correctionScale);
        x /= correctionScale;
        y /= correctionScale;
        x -= width / 2;
        for (let i = 0; i < value.length; i++) {
            let item = canvases[value[i]];
            ctx.drawImage(item.canvas, x, y - item.height / 2);
            x += item.width - 2 * cache.lineWidth;
        }
    } else {
        let cache = getNameCache(value, size);
        cache.accessTime = syncAppStamp;
        let canvas = cache.canvas,
            correctionScale = drawSize / cache.size;
        ctx.scale(correctionScale, correctionScale);
        x /= correctionScale;
        y /= correctionScale;
        ctx.drawImage(canvas, x - canvas.width / 2, y - canvas.height / 2);
    }
    ctx.restore();
}

let mouseInterval = null;

self.onmessage = function (e) {
    let data = e.data;
    switch (data.cmd) {
        case "init": {
            config = Object.assign(config, data.config || {});
            mainCanvas = data.canvas;
            let mode = data.renderMode || "auto";
            if (mode !== "2d" && typeof WebGLRenderer !== "undefined" && !settings.jellyPhysics) {
                glRenderer = WebGLRenderer.tryCreate(mainCanvas, mode);
            }
            if (!glRenderer) {
                mainCtx = mainCanvas.getContext("2d");
            }
            if (!leaderboard.canvas) leaderboard.canvas = new OffscreenCanvas(1, 1);
            if (!chat.canvas) chat.canvas = new OffscreenCanvas(1, 1);
            if (!stats.canvas) stats.canvas = new OffscreenCanvas(1, 1);
            containerId = data.containerId || "A";
            // 確保 ctx 一律在 init 階段組裝並注入給 proto（即使本 worker 不會連線，
            // 例如 workerC 的 resetKeys/spectate 仍會呼叫 proto.xxx）
            if (!ctx) ctx = buildCtx();
            if (proto && proto.init) proto.init(ctx);
            if (data.server) wsInit(data.server);
            scheduleDraw();
            break;
        }
        case "setPaused": {
            let wantPaused = !!data.paused;
            if (wantPaused === renderPaused) break;
            renderPaused = wantPaused;
            if (renderPaused) {
                if (config.transparentBg) {
                    if (glRenderer) glRenderer.clearTransparent();
                    else if (mainCtx && mainCanvas) mainCtx.clearRect(0, 0, mainCanvas.width, mainCanvas.height);
                }
            } else {
                syncAppStamp = Date.now();
                _drawList = [];
                _sortFrame = 0;
                _lastCamPostKey = "";
                _bgWorkerCacheKey = "";
                scheduleDraw();
            }
            break;
        }
        case "setRenderConfig": {
            config = Object.assign(config, data.config);
            _lastCamPostKey = "";
            break;
        }
        case "setCameraOffset": {
            cameraOffsetX = data.x || 0;
            cameraOffsetY = data.y || 0;
            break;
        }
        case "setStitchedMode": {
            stitchedMode = !!data.enabled;
            _lastCamPostKey = "";
            if (stitchedMode) {
                stitchedZoom = data.zoom || 1;
                stitchedCenterX = data.centerX !== undefined ? data.centerX : camera.x;
                stitchedCenterY = data.centerY !== undefined ? data.centerY : camera.y;
            } else {
                stitchedZoom = 1;
                stitchedCenterX = camera.x;
                stitchedCenterY = camera.y;
            }
            break;
        }
        case "setCamera": {
            if (!config.hasConnection) {
                target.x = data.x;
                target.y = data.y;
                target.z = data.z;
                if (data.border && data.border.width > 0 && data.border.height > 0) {
                    border.left = data.border.left;
                    border.top = data.border.top;
                    border.right = data.border.right;
                    border.bottom = data.border.bottom;
                    border.width = data.border.width;
                    border.height = data.border.height;
                    border.centerX = data.border.centerX;
                    border.centerY = data.border.centerY;
                    mapCenterSet = 1;
                }
            }
            break;
        }
        case "fillGaps": {
            break;
        }
        case "resize": {
            if (data.renderScale) {
                renderScale = Math.max(0.25, Math.min(1.0, Number(data.renderScale) || 1.0));
            }
            if (glRenderer) {
                glRenderer.resize(data.width, data.height);
            } else {
                mainCanvas.width = data.width;
                mainCanvas.height = data.height;
            }
            _bgWorkerCacheKey = "";
            camera.viewMult = Math.sqrt(Math.min(data.height / 1080, data.width / 1920));
            break;
        }
        case "setZoom": {
            manualZoom = true;
            mouse.z = data.z;
            break;
        }
        case "setAutoZoom": {
            autoZoomEnabled = !!data.enabled;
            break;
        }
        case "setSpawnTarget": {
            spawnTarget = { x: data.x, y: data.y };
            break;
        }
        case "resetKeys": {
            // 跨協議全部重置（避免切 proto 後只清單一協議的鍵）
            _resetAllPressedKeys();
            if (proto && proto.resetKeysState) proto.resetKeysState();
            break;
        }
        case "play": {
            if (proto) proto.sendPlay(data.name, spawnTarget);
            spawnTarget = null;
            break;
        }
        case "mouseMove": {
            let zoom = stitchedMode ? stitchedZoom : camera.z;
            let centerX = stitchedMode ? stitchedCenterX : camera.x;
            let centerY = stitchedMode ? stitchedCenterY : camera.y;
            let mx = data.x * renderScale;
            let my = data.y * renderScale;
            let posX = (mx - mainCanvas.width / 2) / zoom + centerX;
            let posY = (my - mainCanvas.height / 2) / zoom + centerY;
            if (proto) proto.sendMouseMove(posX, posY);
            break;
        }
        case "keyDown": {
            if (proto) proto.handleKeyDown(data.keyCode);
            break;
        }
        case "keyUp": {
            if (proto) proto.handleKeyUp(data.keyCode);
            break;
        }
        case "sendChat": {
            if (proto) proto.sendChat(data.text);
            break;
        }
        case "setSettings": {
            Object.assign(settings, data.settings);
            break;
        }
        case "setColors": {
            let changed = (data.lbColor || "") !== lbColorValue ||
                          (data.nameColor || "") !== nameColorValue ||
                          (data.cellBorderColor || "") !== cellBorderColorValue;
            lbColorValue = data.lbColor || "";
            nameColorValue = data.nameColor || "";
            cellBorderColorValue = data.cellBorderColor || "";
            soundsVolumeValue = data.soundsVolume || 0.5;
            // 預先建構 strokeStyle 字串，避免每幀每細胞重算長度與字串拼接（P1.6）
            if (changed || _strokeColorCacheKey == null) {
                if (cellBorderColorValue.length === 3 || cellBorderColorValue.length === 6) {
                    _strokeColorCacheKey = "#" + cellBorderColorValue;
                    _strokeColorCacheIsValid = true;
                } else {
                    _strokeColorCacheKey = "";
                    _strokeColorCacheIsValid = false;
                }
            }
            break;
        }
        case "setContainerRing": {
            isActiveContainer = !!data.active;
            if (data.colorActive) ringColorActive = data.colorActive;
            if (data.colorInactive) ringColorInactive = data.colorInactive;
            if (data.width) ringWidth = Math.max(1, Math.min(100, parseInt(data.width) || 6));
            break;
        }
        case "setGifSettings": {
            settings.gifSpeed = Math.max(0.1, Math.min(5, parseFloat(data.speed) || 1));
            settings.gifFreezeFirst = !!data.freezeFirst;
            break;
        }
        case "setChatHistoryMode": {
            chatHistoryMode = !!data.enabled;
            drawChat();
            break;
        }
        case "spectate": {
            if (proto) proto.spectate();
            stats.maxScore = 0;
            self.postMessage({ cmd: "hideOverlay" });
            break;
        }
        case "connect": {
            rtcFallbackForced = false;
            if (config.hasConnection) wsInit(data.server);
            break;
        }
        case "rtcOpen": {
            transportMode = "p2p";
            rtcActive = true;
            if (proto) proto.onOpen();
            break;
        }
        case "rtcMessage": {
            syncUpdStamp = Date.now();
            if (proto) proto.parseMessage({ data: data.data });
            break;
        }
        case "rtcFallback": {
            rtcActive = false;
            if (WS_URL) openWebSocketDirect(WS_URL);
            break;
        }
        case "rtcClosed": {
            wsClose({ migrating: !!data.migrating });
            break;
        }
    }
};
