"use strict";

var ContainerManager = (function () {
    function ContainerManager(containerLayout) {
        this.containerLayout = containerLayout;
        this.workerA = null;
        this.workerB = null;
        this.workerC = null;
        this.activeContainer = "A";
        this.isDeadA = true;
        this.isDeadB = true;
        this.isConnectedA = false;
        this.isConnectedB = false;
        this.hasPlayedA = false;
        this.hasPlayedB = false;
        this.overlayShown = true;
        this.currentMode = 1;
        this.cameraA = { x: 0, y: 0, z: 1, zScale: 1, viewMult: 1, targetZ: 1 };
        this.cameraB = { x: 0, y: 0, z: 1, zScale: 1, viewMult: 1, targetZ: 1 };
        this.borderA = { left: -2000, right: 2000, top: -2000, bottom: 2000, width: 4000, height: 4000, centerX: -1, centerY: -1 };
        this.borderB = { left: -2000, right: 2000, top: -2000, bottom: 2000, width: 4000, height: 4000, centerX: -1, centerY: -1 };
        this.lastNameA = "";
        this.lastNameB = "";
        this.mode3Config = {
            defaultZoom: 0.1,
            minZoom: 0.00001,
            maxZoom: 5.0,
            zoomSensitivity: 0.98
        };
        if (typeof window !== 'undefined' && window.CLIENT_CONFIG) {
            if (window.CLIENT_CONFIG.mode3DefaultZoom !== undefined) this.mode3Config.defaultZoom = window.CLIENT_CONFIG.mode3DefaultZoom;
            if (window.CLIENT_CONFIG.mode3MinZoom !== undefined) this.mode3Config.minZoom = window.CLIENT_CONFIG.mode3MinZoom;
            if (window.CLIENT_CONFIG.mode3MaxZoom !== undefined) this.mode3Config.maxZoom = window.CLIENT_CONFIG.mode3MaxZoom;
            if (window.CLIENT_CONFIG.mode3ZoomSensitivity !== undefined) this.mode3Config.zoomSensitivity = window.CLIENT_CONFIG.mode3ZoomSensitivity;
        }
        this.manualStitchedZoom = this.mode3Config.defaultZoom;
        this.autoZoomDisabled = true;
        this.renderScale = 1.0;
        this._syncPending = false;
        this._syncRAF = 0;
        this._syncFrameCount = 0;
        this._prevSync = null;
        this.rtcPeers = {};
        this.settings = {};
        var self = this;
        this.containerLayout.setResizeCallback(function (dims) {
            self._applyResize(dims);
        });
    }

    ContainerManager.prototype.spawn = function (canvasA, canvasB, canvasC, server, _unused) {
        var self = this;

        this.server = server;
        // normalize: 字串 address → { address, engine } 物件（與「connect」訊息格式對齊）
        var serverObj;
        if (server && typeof server === "object") serverObj = server;
        else serverObj = { address: server, engine: window.getServerEngine(server), clientConfig: window.CLIENT_CONFIG };

        this.workerA = new Worker("assets/js/gameWorker.js?v=gl7");
        this.workerB = new Worker("assets/js/gameWorker.js?v=gl7");
        this.workerC = new Worker("assets/js/gameWorker.js?v=gl7");

        var sW = window.innerWidth;
        var sH = window.innerHeight;

        this.workerA.onmessage = function (e) { self._handleWorkerMessage("A", e.data); };
        this.workerB.onmessage = function (e) { self._handleWorkerMessage("B", e.data); };
        this.workerC.onmessage = function (e) { self._handleWorkerMessage("C", e.data); };

        var offA = canvasA.transferControlToOffscreen();
        var offB = canvasB.transferControlToOffscreen();
        var offC = canvasC.transferControlToOffscreen();

        var rMode = (typeof window !== "undefined" && window.CLIENT_CONFIG && window.CLIENT_CONFIG.renderMode) || "auto";
        var rScale = (typeof window !== "undefined" && window.CLIENT_CONFIG && Number(window.CLIENT_CONFIG.renderScale)) || 1.0;
        this.renderScale = Math.max(0.25, Math.min(1.0, rScale));

        this.workerA.postMessage({
            cmd: "init",
            canvas: offA,
            config: { drawBackground: true, drawCells: true, transparentBg: false, hasConnection: true, drawUI: true },
            containerId: "A",
            renderMode: rMode,
            server: serverObj
        }, [offA]);

        this.workerB.postMessage({
            cmd: "init",
            canvas: offB,
            config: { drawBackground: true, drawCells: true, transparentBg: false, hasConnection: true, drawUI: true },
            containerId: "B",
            renderMode: rMode,
            server: serverObj
        }, [offB]);

        this.workerC.postMessage({
            cmd: "init",
            canvas: offC,
            config: { drawBackground: true, drawCells: false, transparentBg: false, hasConnection: false, drawUI: false },
            renderMode: rMode
        }, [offC]);

        var scaledW = Math.max(1, Math.round(sW * this.renderScale));
        var scaledH = Math.max(1, Math.round(sH * this.renderScale));
        this.workerA.postMessage({ cmd: "resize", width: scaledW, height: scaledH, renderScale: this.renderScale });
        this.workerB.postMessage({ cmd: "resize", width: scaledW, height: scaledH, renderScale: this.renderScale });
        this.workerC.postMessage({ cmd: "resize", width: scaledW, height: scaledH, renderScale: this.renderScale });
        this._updateWorkerRenderState();
    };

    ContainerManager.prototype.setRenderScale = function (scale) {
        var next = Math.max(0.25, Math.min(1.0, Number(scale) || 1.0));
        this.renderScale = next;
        this._prevSync = null;
        this.containerLayout.onResize();
        if (this.currentMode === 3) this._syncBackgroundWorker();
    };

    ContainerManager.prototype._applyResize = function (dims) {
        var rs = this.renderScale || 1.0;
        if (this.workerA && dims.a) {
            this.workerA.postMessage({ cmd: "resize", width: Math.max(1, Math.round(dims.a.w * rs)), height: Math.max(1, Math.round(dims.a.h * rs)), renderScale: rs });
        }
        if (this.workerB && dims.b) {
            this.workerB.postMessage({ cmd: "resize", width: Math.max(1, Math.round(dims.b.w * rs)), height: Math.max(1, Math.round(dims.b.h * rs)), renderScale: rs });
        }
        if (this.workerC && dims.c) {
            this.workerC.postMessage({ cmd: "resize", width: Math.max(1, Math.round(dims.c.w * rs)), height: Math.max(1, Math.round(dims.c.h * rs)), renderScale: rs });
        }
    };

    ContainerManager.prototype._handleWorkerMessage = function (id, data) {
        switch (data.cmd) {
            case "dead":
                if (id === "A") this.isDeadA = true;
                if (id === "B") this.isDeadB = true;
                if (this.isDeadA && this.isDeadB) {
                    this.showOverlay();
                }
                // 死亡立刻重算 midX/zC 並推給 workerC，避免模式 3 視角鎖在死亡位置
                if (this.currentMode === 3) this._syncBackgroundWorker();
                this._updateWorkerRenderState();
                if (typeof this.onDeathChange === "function") this.onDeathChange();
                break;

            case "hideOverlay":
                this.hideOverlay();
                break;

            case "cameraUpdate":
                if (id === "A") {
                    this.cameraA = data.camera;
                    this.borderA = data.border;
                    this.isConnectedA = !!data.isConnected;
                } else if (id === "B") {
                    this.cameraB = data.camera;
                    this.borderB = data.border;
                    this.isConnectedB = !!data.isConnected;
                }

                if (id === "A" || id === "B") {
                    if (this.currentMode === 3) {
                        // 即時觸發同步：免去 RAF poll 的 1~2 幀延遲
                        this._syncBackgroundWorker();
                        this._syncPending = false;
                    }
                }
                break;

            case "playSound":
                this._playSound(data.type);
                break;

            case "chatUpdate":
                break;

            case "error":
                // 在 connecting 區顯示錯誤訊息（取代靜默丟失）
                try {
                    var errEl = document.getElementById("connecting");
                    if (errEl) {
                        errEl.style.display = "block";
                        var h2err = errEl.querySelector("h2");
                        if (h2err) h2err.textContent = "連線錯誤";
                    }
                } catch (e) {}
                break;

            case "status":
                var connEl = document.getElementById("connecting");
                if (data.text === "connecting" && connEl) connEl.style.display = "block";
                else if (data.text === "connected" && connEl) {
                    connEl.style.display = "none";
                    var h2cn = connEl.querySelector("h2");
                    if (h2cn) h2cn.textContent = "連線中...";
                }
                else if (data.text === "disconnected" && connEl) {
                    connEl.style.display = "block";
                    var h2dis = connEl.querySelector("h2");
                    if (h2dis) h2dis.textContent = "連線中...";
                }
                break;

            case "rtcConnect":
                this._startRTC(id, data);
                break;

            case "rtcSend":
                this._sendRTC(id, data.data);
                break;

            case "rtcClose":
                this._closeRTC(id, true);
                break;
        }
    };

    ContainerManager.prototype._getWorkerById = function (id) {
        if (id === "A") return this.workerA;
        if (id === "B") return this.workerB;
        return this.workerC;
    };

    ContainerManager.prototype._closeRTC = function (id, silent) {
        var entry = this.rtcPeers[id];
        if (!entry) return;
        delete this.rtcPeers[id];
        if (entry.timer) clearTimeout(entry.timer);
        try {
            if (entry.dc) {
                entry.dc.onopen = null;
                entry.dc.onmessage = null;
                entry.dc.onclose = null;
                entry.dc.onerror = null;
                entry.dc.close();
            }
        } catch (e) {}
        try {
            if (entry.pc) {
                entry.pc.onconnectionstatechange = null;
                entry.pc.onicecandidate = null;
                entry.pc.close();
            }
        } catch (e) {}
        if (!silent && entry.opened) {
            var w = this._getWorkerById(id);
            if (w) w.postMessage({ cmd: "rtcClosed", migrating: !!entry.migrating });
        }
    };

    ContainerManager.prototype._sendRTC = function (id, data) {
        var entry = this.rtcPeers[id];
        if (!entry || !entry.dc || entry.dc.readyState !== "open") return;
        try {
            entry.dc.send(data);
        } catch (e) {}
    };

    ContainerManager.prototype._startRTC = function (id, msg) {
        var self = this;
        var w = this._getWorkerById(id);
        this._closeRTC(id, true);
        if (typeof RTCPeerConnection === "undefined") {
            if (w) w.postMessage({ cmd: "rtcFallback", reason: "no-webrtc" });
            return;
        }
        var iceServers = [];
        if (msg.stunUrls && msg.stunUrls.length) {
            iceServers.push({ urls: msg.stunUrls });
        } else {
            iceServers.push({ urls: ["stun:stun.l.google.com:19302", "stun:stun.cloudflare.com:3478"] });
        }
        var pc, dc;
        try {
            pc = new RTCPeerConnection({ iceServers: iceServers });
            dc = pc.createDataChannel("agar2", { ordered: true });
            dc.binaryType = "arraybuffer";
        } catch (e) {
            if (w) w.postMessage({ cmd: "rtcFallback", reason: "pc-init-failed" });
            return;
        }
        var entry = { pc: pc, dc: dc, opened: false, migrating: false, timer: null, fallbackSent: false };
        this.rtcPeers[id] = entry;

        function failFallback(reason) {
            if (self.rtcPeers[id] !== entry || entry.opened || entry.fallbackSent) return;
            entry.fallbackSent = true;
            self._closeRTC(id, true);
            if (w) w.postMessage({ cmd: "rtcFallback", reason: reason });
        }

        entry.timer = setTimeout(function () { failFallback("timeout"); }, 6000);

        dc.onopen = function () {
            if (self.rtcPeers[id] !== entry) return;
            entry.opened = true;
            if (entry.timer) { clearTimeout(entry.timer); entry.timer = null; }
            if (w) w.postMessage({ cmd: "rtcOpen" });
        };

        dc.onmessage = function (evt) {
            if (self.rtcPeers[id] !== entry) return;
            if (evt.data instanceof ArrayBuffer) {
                var u8 = new Uint8Array(evt.data);
                if (u8.length === 1 && u8[0] === 0xFF) {
                    entry.migrating = true;
                    return;
                }
                if (w) w.postMessage({ cmd: "rtcMessage", data: evt.data }, [evt.data]);
            }
        };

        dc.onclose = function () {
            if (self.rtcPeers[id] !== entry) return;
            if (!entry.opened) failFallback("dc-closed");
            else self._closeRTC(id, false);
        };

        dc.onerror = function () {
            if (self.rtcPeers[id] !== entry) return;
            if (!entry.opened) failFallback("dc-error");
        };

        pc.onconnectionstatechange = function () {
            if (self.rtcPeers[id] !== entry) return;
            var st = pc.connectionState;
            if (st === "failed" || st === "closed") {
                if (!entry.opened) failFallback("ice-failed");
                else self._closeRTC(id, false);
            }
        };

        pc.createOffer().then(function (offer) {
            return pc.setLocalDescription(offer);
        }).then(function () {
            return new Promise(function (resolve) {
                if (pc.iceGatheringState === "complete") return resolve();
                var done = false;
                var gt = setTimeout(function () { if (!done) { done = true; resolve(); } }, 2500);
                pc.onicegatheringstatechange = function () {
                    if (pc.iceGatheringState === "complete" && !done) {
                        done = true;
                        clearTimeout(gt);
                        resolve();
                    }
                };
            });
        }).then(function () {
            if (self.rtcPeers[id] !== entry || !pc.localDescription) return null;
            return fetch(msg.url || "/rtc-offer", {
                method: "POST",
                headers: { "Content-Type": "application/json" },
                body: JSON.stringify({ type: "offer", sdp: pc.localDescription.sdp })
            });
        }).then(function (resp) {
            if (!resp) return null;
            if (!resp.ok) throw new Error("HTTP " + resp.status);
            return resp.json();
        }).then(function (answer) {
            if (!answer || self.rtcPeers[id] !== entry) return;
            return pc.setRemoteDescription(new RTCSessionDescription(answer));
        }).catch(function (err) {
            failFallback(err && err.message ? err.message : "offer-failed");
        });
    };

    ContainerManager.prototype._startSyncLoop = function () {
        var self = this;
        if (this._syncRAF) return;
        // 改為心跳保險：每秒強制刷一次 _syncBackgroundWorker，
        // 主同步靠 _handleWorkerMessage cameraUpdate 即時觸發（省延遲）
        function loop() {
            if (self.currentMode !== 3) {
                self._syncRAF = 0;
                return;
            }
            self._syncFrameCount++;
            // 每秒（60 幀）至少強刷一次，補上 worker 沒 post cameraUpdate 的邊界情境
            if (self._syncFrameCount % 60 === 0) {
                // 若動態有變化 _prevSync 會自動放行；沒變化就當 noop
                self._syncBackgroundWorker();
            }
            self._syncRAF = requestAnimationFrame(loop);
        }
        self._syncRAF = requestAnimationFrame(loop);
    };

    ContainerManager.prototype._stopSyncLoop = function () {
        this._syncPending = false;
        this._prevSync = null; // 離開模式 3 重置 dedup，下次回到模式 3 一定先推一次
        if (this._syncRAF) {
            cancelAnimationFrame(this._syncRAF);
            this._syncRAF = 0;
        }
    };

    ContainerManager.prototype._syncBackgroundWorker = function () {
        var rs = this.renderScale || 1.0;
        var sW = window.innerWidth * rs;
        var sH = window.innerHeight * rs;
        var onlyAliveA = !this.isDeadA && this.isDeadB;
        var onlyAliveB = this.isDeadA && !this.isDeadB;
        var bothAlive = !this.isDeadA && !this.isDeadB;
        // 用 centerX !== -1 判 borderA 是否已從伺服器收到（worker 預設 -1），避免對稱地圖 centerX=0 被誤判
        var refBorder = (this.borderA.centerX !== -1 || this.borderA.centerY !== -1) ? this.borderA
                        : (this.borderB.centerX !== -1 || this.borderB.centerY !== -1) ? this.borderB
                        : { left: -2000, right: 2000, top: -2000, bottom: 2000, width: 4000, height: 4000, centerX: 0, centerY: 0 };
        var midX, midY, zC;
        var manualZ = this.manualStitchedZoom * rs;

        if (onlyAliveA) {
            midX = this.cameraA.x;
            midY = this.cameraA.y;
            zC = this.autoZoomDisabled ? manualZ : (this.cameraA.targetZ || this.cameraA.z || 1);
        } else if (onlyAliveB) {
            midX = this.cameraB.x;
            midY = this.cameraB.y;
            zC = this.autoZoomDisabled ? manualZ : (this.cameraB.targetZ || this.cameraB.z || 1);
        } else if (bothAlive) {
            var validA = this.isConnectedA && (this.cameraA.x !== 0 || this.cameraA.y !== 0);
            var validB = this.isConnectedB && (this.cameraB.x !== 0 || this.cameraB.y !== 0);
            if (validA && !validB) {
                midX = this.cameraA.x;
                midY = this.cameraA.y;
                zC = this.autoZoomDisabled ? manualZ : (this.cameraA.targetZ || this.cameraA.z || 1);
            } else if (validB && !validA) {
                midX = this.cameraB.x;
                midY = this.cameraB.y;
                zC = this.autoZoomDisabled ? manualZ : (this.cameraB.targetZ || this.cameraB.z || 1);
            } else if (!validA && !validB) {
                midX = refBorder.centerX || 0;
                midY = refBorder.centerY || 0;
                zC = manualZ;
            } else {
                midX = (this.cameraA.x + this.cameraB.x) / 2;
                midY = (this.cameraA.y + this.cameraB.y) / 2;

                if (this.autoZoomDisabled) {
                    zC = manualZ;
                } else {
                    var zA = this.cameraA.z || 1;
                    var zB = this.cameraB.z || 1;
                    var halfWA = (sW / 2) / zA;
                    var halfHA = (sH / 2) / zA;
                    var halfWB = (sW / 2) / zB;
                    var halfHB = (sH / 2) / zB;

                    var dxA = Math.abs(this.cameraA.x - midX) + halfWA;
                    var dxB = Math.abs(this.cameraB.x - midX) + halfWB;
                    var dyA = Math.abs(this.cameraA.y - midY) + halfHA;
                    var dyB = Math.abs(this.cameraB.y - midY) + halfHB;

                    var maxHalfW = Math.max(dxA, dxB);
                    var maxHalfH = Math.max(dyA, dyB);
                    var marginFactor = 1.1;

                    zC = Math.min(sW / (maxHalfW * 2 * marginFactor), sH / (maxHalfH * 2 * marginFactor));
                    if (zC < 0.00001) zC = 0.00001;
                }
            }
        } else {
            var specCam = this.activeContainer === "B" ? this.cameraB : this.cameraA;
            var specConn = this.activeContainer === "B" ? this.isConnectedB : this.isConnectedA;
            if (specConn && (specCam.x !== 0 || specCam.y !== 0)) {
                midX = specCam.x;
                midY = specCam.y;
                zC = this.autoZoomDisabled ? manualZ : (specCam.targetZ || specCam.z || manualZ);
            } else {
                midX = refBorder.centerX || 0;
                midY = refBorder.centerY || 0;
                zC = manualZ;
            }
        }

        var cur = (~~(midX * 10)) + "," + (~~(midY * 10)) + "," + (zC.toFixed(6)) + "," + (manualZ.toFixed(6));
        if (this._prevSync === cur) return;
        this._prevSync = cur;

        this.workerC.postMessage({
            cmd: "setCamera",
            x: midX,
            y: midY,
            z: zC,
            border: refBorder
        });

        this.workerC.postMessage({
            cmd: "setStitchedMode",
            enabled: true,
            zoom: zC,
            centerX: midX,
            centerY: midY
        });

        this.workerA.postMessage({
            cmd: "setStitchedMode",
            enabled: true,
            zoom: zC,
            centerX: midX,
            centerY: midY
        });

        this.workerB.postMessage({
            cmd: "setStitchedMode",
            enabled: true,
            zoom: zC,
            centerX: midX,
            centerY: midY
        });
    };

    ContainerManager.prototype._playSound = function (type) {
        try {
            var audio = new Audio(type === "pellet" ? "./assets/sound/pellet.mp3" : "./assets/sound/eat.mp3");
            audio.volume = parseFloat(document.getElementById("soundsVolume").value || "0.5");
            audio.play();
        } catch (e) {}
    };

    ContainerManager.prototype._updateWorkerRenderState = function () {
        var mode = this.currentMode;
        var pauseA = false, pauseB = false, pauseC = true;
        var drawCellsA = true, drawCellsB = true;
        if (mode === 1) {
            pauseA = this.activeContainer !== "A";
            pauseB = this.activeContainer !== "B";
            pauseC = true;
        } else if (mode === 2) {
            pauseA = false;
            pauseB = false;
            pauseC = true;
        } else if (mode === 3) {
            pauseC = false;
            var onlyAliveA = !this.isDeadA && this.isDeadB;
            var onlyAliveB = this.isDeadA && !this.isDeadB;
            var bothAlive = !this.isDeadA && !this.isDeadB;
            if (bothAlive) {
                pauseA = false; pauseB = false;
                drawCellsA = true; drawCellsB = true;
            } else if (onlyAliveA) {
                pauseA = false; pauseB = true;
                drawCellsA = true; drawCellsB = false;
            } else if (onlyAliveB) {
                pauseA = true; pauseB = false;
                drawCellsA = false; drawCellsB = true;
            } else {
                // Both dead / spectating: render only active container on top of workerC
                pauseA = this.activeContainer !== "A";
                pauseB = this.activeContainer !== "B";
                drawCellsA = !pauseA;
                drawCellsB = !pauseB;
            }
            if (this.workerA) this.workerA.postMessage({ cmd: "setRenderConfig", config: { drawCells: drawCellsA } });
            if (this.workerB) this.workerB.postMessage({ cmd: "setRenderConfig", config: { drawCells: drawCellsB } });
        }
        if (this.workerA) this.workerA.postMessage({ cmd: "setPaused", paused: pauseA });
        if (this.workerB) this.workerB.postMessage({ cmd: "setPaused", paused: pauseB });
        if (this.workerC) this.workerC.postMessage({ cmd: "setPaused", paused: pauseC });
        this._updateDrawUI();
    };

    ContainerManager.prototype.setActive = function (container) {
        this.activeContainer = container;
        this._updateDrawUI();
        this._updateContainerRing();
        if (this.currentMode === 3) {
            this._prevSync = null;
            this._syncBackgroundWorker();
        }
        this._updateWorkerRenderState();
    };

    ContainerManager.prototype.getActiveWorker = function () {
        return this.activeContainer === "A" ? this.workerA : this.workerB;
    };

    ContainerManager.prototype.hasPlayed = function (container) {
        return container === "A" ? this.hasPlayedA : this.hasPlayedB;
    };

    ContainerManager.prototype.isDead = function (container) {
        return container === "A" ? this.isDeadA : this.isDeadB;
    };

    ContainerManager.prototype.getLastName = function (container) {
        return container === "A" ? this.lastNameA : this.lastNameB;
    };

    ContainerManager.prototype.getAllWorkers = function () {
        return [this.workerA, this.workerB, this.workerC].filter(function (w) { return w != null; });
    };

    ContainerManager.prototype._updateDrawUI = function () {
        if (this.currentMode === 3) {
            var onlyAliveA = !this.isDeadA && this.isDeadB;
            var onlyAliveB = this.isDeadA && !this.isDeadB;
            var drawUI_A, drawUI_B;
            if (onlyAliveA) {
                drawUI_A = true; drawUI_B = false;
            } else if (onlyAliveB) {
                drawUI_A = false; drawUI_B = true;
            } else {
                drawUI_A = this.activeContainer === "A";
                drawUI_B = this.activeContainer === "B";
            }
            if (this.workerA) this.workerA.postMessage({ cmd: "setRenderConfig", config: { drawUI: drawUI_A } });
            if (this.workerB) this.workerB.postMessage({ cmd: "setRenderConfig", config: { drawUI: drawUI_B } });
        } else {
            if (this.workerA) this.workerA.postMessage({ cmd: "setRenderConfig", config: { drawUI: true } });
            if (this.workerB) this.workerB.postMessage({ cmd: "setRenderConfig", config: { drawUI: true } });
        }
    };

    ContainerManager.prototype._updateContainerRing = function () {
        var ringActiveEl = document.getElementById("ringColorActive");
        var ringInactiveEl = document.getElementById("ringColorInactive");
        var ringWidthEl = document.getElementById("ringWidth");
        var colorActive = ringActiveEl ? ringActiveEl.value : "FF0000";
        var colorInactive = ringInactiveEl ? ringInactiveEl.value : "0088FF";
        var width = ringWidthEl ? ringWidthEl.value : "6";
        if (colorActive && colorActive.charAt(0) !== "#") colorActive = "#" + colorActive;
        if (colorInactive && colorInactive.charAt(0) !== "#") colorInactive = "#" + colorInactive;
        var activeWorker = this.activeContainer === "A" ? this.workerA : this.workerB;
        var inactiveWorker = this.activeContainer === "A" ? this.workerB : this.workerA;
        if (activeWorker) activeWorker.postMessage({
            cmd: "setContainerRing", active: true,
            colorActive: colorActive, colorInactive: colorInactive, width: width
        });
        if (inactiveWorker) inactiveWorker.postMessage({
            cmd: "setContainerRing", active: false,
            colorActive: colorActive, colorInactive: colorInactive, width: width
        });
    };

    ContainerManager.prototype._resetStitchedMode = function () {
        var self = this;
        var ops = [
            [this.workerA, [{ cmd: "setStitchedMode", enabled: false }, { cmd: "setCameraOffset", x: 0, y: 0 }]],
            [this.workerB, [{ cmd: "setStitchedMode", enabled: false }, { cmd: "setCameraOffset", x: 0, y: 0 }]],
            [this.workerC, [{ cmd: "setStitchedMode", enabled: false }, { cmd: "setCameraOffset", x: 0, y: 0 }]]
        ];
        ops.forEach(function (entry) {
            var w = entry[0], msgs = entry[1];
            if (w) msgs.forEach(function (m) { w.postMessage(m); });
        });
        this._stopSyncLoop();
        this._prevSync = null; // 重設 dedup，避免回到 mode 3 時 cur 與舊 _prevSync 撞同值而跳過推送
    };

    ContainerManager.prototype.setDisplayMode = function (mode) {
        this.currentMode = mode;
        this.manualStitchedZoom = this.mode3Config.defaultZoom;
        var configA, configB, configC;

        switch (mode) {
            case 1: case 2:
                configA = { drawBackground: true, drawCells: true, transparentBg: false, hasConnection: true, drawUI: true };
                configB = { drawBackground: true, drawCells: true, transparentBg: false, hasConnection: true, drawUI: true };
                configC = { drawBackground: true, drawCells: false, transparentBg: false, hasConnection: false, drawUI: false };
                this._resetStitchedMode();
                break;
            case 3:
                configA = {
                    drawBackground: false,
                    drawCells: true,
                    transparentBg: true,
                    hasConnection: true,
                    drawUI: this.activeContainer === "A"
                };
                configB = {
                    drawBackground: false,
                    drawCells: true,
                    transparentBg: true,
                    hasConnection: true,
                    drawUI: this.activeContainer === "B"
                };
                configC = { drawBackground: true, drawCells: false, transparentBg: false, hasConnection: false, drawUI: false };
                this._syncBackgroundWorker();
                this._startSyncLoop();
                this._updateContainerRing();
                break;
        }

        if (this.workerA) this.workerA.postMessage({ cmd: "setRenderConfig", config: configA });
        if (this.workerB) this.workerB.postMessage({ cmd: "setRenderConfig", config: configB });
        if (this.workerC) this.workerC.postMessage({ cmd: "setRenderConfig", config: configC });
        this._updateWorkerRenderState();
    };

    ContainerManager.prototype.buildPlayerName = function (container) {
        var skinId = container === "A" ? "skinA" : "skinB";
        var nameId = container === "A" ? "nameA" : "nameB";
        var skinEl = document.getElementById(skinId);
        var nameEl = document.getElementById(nameId);
        var skin = skinEl ? skinEl.value.trim() : "";
        var name = nameEl ? nameEl.value.trim() : "";
        return skin ? "<" + skin + ">" + name : name;
    };

    ContainerManager.prototype.playA = function (name) {
        this.isDeadA = false;
        this.hasPlayedA = true;
        this.lastNameA = name;
        if (this.workerA) {
            if (!this.isDeadB) {
                this.workerA.postMessage({ cmd: "setSpawnTarget", x: this.cameraB.x, y: this.cameraB.y });
            }
            this.workerA.postMessage({ cmd: "play", name: name });
        }
        if (this.currentMode === 3) {
            this._prevSync = null;
            this._syncBackgroundWorker();
        }
        this._updateWorkerRenderState();
        if (typeof this.onDeathChange === "function") this.onDeathChange();
    };

    ContainerManager.prototype.playB = function (name) {
        this.isDeadB = false;
        this.hasPlayedB = true;
        this.lastNameB = name;
        if (this.workerB) {
            if (!this.isDeadA) {
                this.workerB.postMessage({ cmd: "setSpawnTarget", x: this.cameraA.x, y: this.cameraA.y });
            }
            this.workerB.postMessage({ cmd: "play", name: name });
        }
        if (this.currentMode === 3) {
            this._prevSync = null;
            this._syncBackgroundWorker();
        }
        this._updateWorkerRenderState();
        if (typeof this.onDeathChange === "function") this.onDeathChange();
    };

    ContainerManager.prototype.spectateA = function () {
        if (this.workerA) this.workerA.postMessage({ cmd: "spectate" });
        if (this.currentMode === 3) {
            this._prevSync = null;
            this._syncBackgroundWorker();
        }
        this._updateWorkerRenderState();
    };

    ContainerManager.prototype.spectateB = function () {
        if (this.workerB) this.workerB.postMessage({ cmd: "spectate" });
        if (this.currentMode === 3) {
            this._prevSync = null;
            this._syncBackgroundWorker();
        }
        this._updateWorkerRenderState();
    };

    ContainerManager.prototype.showOverlay = function () {
        this.overlayShown = true;
        var el = document.getElementById("overlays");
        if (el) el.style.display = "block";
    };

    ContainerManager.prototype.hideOverlay = function () {
        this.overlayShown = false;
        var el = document.getElementById("overlays");
        if (el) el.style.display = "none";
        try {
            if (document.activeElement && typeof document.activeElement.blur === "function") {
                document.activeElement.blur();
            }
        } catch (e) {}
    };

    ContainerManager.prototype.toggleOverlay = function () {
        if (this.overlayShown) this.hideOverlay();
        else this.showOverlay();
    };

    ContainerManager.prototype.onResize = function () {
        this.containerLayout.onResize();
    };

    ContainerManager.prototype.initLocalStorage = function () {
        $(".save").each(function () {
            var $el = $(this),
                id = $el.data("box-id"),
                value = localStorage.getItem("checkbox-" + id);
            if (value == null) return;
            if ($el.is(":checkbox")) {
                var checked = value === "true";
                $el.prop("checked", checked);
                $el.trigger("change");
            } else {
                $el.val(value);
            }
        });
        $(".save").change(function () {
            var $el = $(this),
                id = $el.data("box-id"),
                value = $el.is(":checkbox") ? $el.prop("checked") : $el.val();
            localStorage.setItem("checkbox-" + id, value);
        });
        if (typeof window.updateSkinPreviewById === "function") {
            window.updateSkinPreviewById("skinA");
            window.updateSkinPreviewById("skinB");
        }
    };

    return ContainerManager;
})();
