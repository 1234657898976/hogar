"use strict";

var InputManager = (function () {
    function InputManager(containerManager, containerLayout) {
        this.containerManager = containerManager;
        this.containerLayout = containerLayout;
        this.activeContainer = "A";
        this.displayMode = 1;
        this.isTyping = false;
        this.chatBox = null;
        this.mouse = { x: 0, y: 0, z: 1 };
        this.mouseDirty = false;
        this.mouseInterval = null;
        this.scrollHandler = null;
    }

    InputManager.prototype.bind = function () {
        var self = this;
        this.chatBox = document.getElementById("chat_textbox");

        window.addEventListener("keydown", function (e) {
            if (e.keyCode === 9) {
                e.preventDefault();
                self._handleTab();
                return;
            }
            if (e.keyCode === 18) {
                e.preventDefault();
                self._handleAlt();
                return;
            }

            if (e.keyCode === 16) {
                if (self.isTyping) return;   // 聊天中按 Shift 不觸發 macro-split
                e.preventDefault();
                self._macroSplit(16);
                return;
            }
            if (e.keyCode === 65 && !self.isTyping) {
                self._macroSplit(3);
                return;
            }
            if (e.keyCode === 68 && !self.isTyping) {
                self._macroSplit(2);
                return;
            }

            if (self.isTyping && e.keyCode !== 13) return;

            switch (e.keyCode) {
                case 13:
                    if (self.isTyping) {
                        self.chatBox.blur();
                        var chatText = self.chatBox.value;
                        if (chatText.length > 0) {
                            self.containerManager.getActiveWorker().postMessage({
                                cmd: "sendChat",
                                text: chatText
                            });
                        }
                        self.chatBox.value = "";
                    } else {
                        self.chatBox.focus();
                    }
                    break;
                case 27:
                    self.containerManager.toggleOverlay();
                    break;
                default:
                    self.containerManager.getActiveWorker().postMessage({
                        cmd: "keyDown",
                        keyCode: e.keyCode
                    });
                    break;
            }
        });

        window.addEventListener("keyup", function (e) {
            if (e.keyCode === 9 || e.keyCode === 18) return;
            if (self.isTyping) return;

            self.containerManager.getActiveWorker().postMessage({
                cmd: "keyUp",
                keyCode: e.keyCode
            });
        });

        if (this.chatBox) {
            this.chatBox.addEventListener("blur", function () {
                self.isTyping = false;
                self.containerManager.getActiveWorker().postMessage({ cmd: "setChatHistoryMode", enabled: false });
            });
            this.chatBox.addEventListener("focus", function () {
                self.isTyping = true;
                self.containerManager.getActiveWorker().postMessage({ cmd: "setChatHistoryMode", enabled: true });
            });
        }

        var canvasContainer = document.getElementById("canvas-container");
        if (canvasContainer) {
            canvasContainer.addEventListener("mousemove", function (e) {
                self.mouse.x = e.clientX;
                self.mouse.y = e.clientY;
                self.mouseDirty = true;
            });
        }

        if (/firefox/i.test(navigator.userAgent)) {
            document.addEventListener("DOMMouseScroll", function (e) {
                self._handleScroll(e.detail || 0);
            }, 0);
        } else {
            document.body.onmousewheel = function (e) {
                self._handleScroll(e.wheelDelta / -120 || 0);
            };
        }

        this.mouseInterval = setInterval(function () {
            if (!self.mouseDirty) return;
            self.mouseDirty = false;
            var w = self.containerManager.getActiveWorker();
            if (w) {
                w.postMessage({ cmd: "mouseMove", x: self.mouse.x, y: self.mouse.y });
            }
        }, 60);
    };

    InputManager.prototype._handleTab = function () {
        this.activeContainer = this.activeContainer === "A" ? "B" : "A";
        this.containerManager.setActive(this.activeContainer);
        this.containerLayout.apply(this.displayMode, this.activeContainer);
        this._updateIndicator();

        var cm = this.containerManager;
        cm.getAllWorkers().forEach(function (w) {
            w.postMessage({ cmd: "resetKeys" });
        });

        var targetDead = cm.isDead(this.activeContainer);
        var bothDead = cm.isDeadA && cm.isDeadB;

        if (bothDead) {
            cm.showOverlay();
        } else if (targetDead) {
            var name = cm.getLastName(this.activeContainer);
            if (!name) name = cm.buildPlayerName(this.activeContainer);
            if (this.activeContainer === "A") {
                cm.playA(name);
            } else {
                cm.playB(name);
            }
            cm.hideOverlay();
        } else {
            cm.hideOverlay();
        }
    };

    InputManager.prototype._handleAlt = function () {
        this.displayMode = this.displayMode % 3 + 1;
        this.containerManager.setDisplayMode(this.displayMode);
        this.containerLayout.apply(this.displayMode, this.activeContainer);

        this.containerManager.getAllWorkers().forEach(function (w) {
            w.postMessage({ cmd: "resetKeys" });
        });

        this._updateIndicator();
    };

    InputManager.prototype._macroSplit = function (count) {
        var cm = this.containerManager;
        var workers = cm.getAllWorkers ? cm.getAllWorkers() : [];
        // 只送給「活躍」的 worker (A 或 B) — 否則 workerC 也會收到 split
        var targetWorker;
        if (cm.activeContainer === "A") targetWorker = cm.workerA || cm.getActiveWorker();
        else targetWorker = cm.workerB || cm.getActiveWorker();
        if (!targetWorker) return;
        for (var i = 0; i < count; i++) {
            (function (delay) {
                setTimeout(function () {
                    // 每次重抓活躍 worker：切 Active 後 split 仍送到當前活躍端
                    var w = (cm.activeContainer === "A" ? cm.workerA : cm.workerB) || targetWorker;
                    w.postMessage({ cmd: "keyDown", keyCode: 32 });
                    setTimeout(function () {
                        w.postMessage({ cmd: "keyUp", keyCode: 32 });
                    }, 30);
                }, 50 * delay);
            })(i);
        }
    };

    InputManager.prototype._handleScroll = function (delta) {
        this.mouse.z *= Math.pow(.85, delta);
        if (this.mouse.z < 0.001) this.mouse.z = 0.001;
        if (this.mouse.z > 100) this.mouse.z = 100;

        if (this.displayMode === 3) {
            var cfg = this.containerManager.mode3Config;
            var factor = Math.pow(cfg.zoomSensitivity, delta);
            this.containerManager.manualStitchedZoom *= factor;
            if (this.containerManager.manualStitchedZoom < cfg.minZoom) this.containerManager.manualStitchedZoom = cfg.minZoom;
            if (this.containerManager.manualStitchedZoom > cfg.maxZoom) this.containerManager.manualStitchedZoom = cfg.maxZoom;
            this.containerManager._syncBackgroundWorker();
        } else {
            this.containerManager.getActiveWorker().postMessage({ cmd: "setZoom", z: this.mouse.z });
        }
    };

    InputManager.prototype._updateIndicator = function () {
        var el = document.getElementById("mode-indicator");
        if (!el) return;
        var modeNames = { 1: "單體", 2: "分屏", 3: "縫合" };
        var deadA = this.containerManager.isDead("A");
        var deadB = this.containerManager.isDead("B");
        var statusA = deadA ? "💀" : "●";
        var statusB = deadB ? "💀" : "●";
        el.textContent = "模式 " + this.displayMode + " (" + modeNames[this.displayMode] + ") | " + statusA + " A | " + statusB + " B | 活躍: " + this.activeContainer;
    };

    InputManager.prototype.getActiveContainer = function () {
        return this.activeContainer;
    };

    InputManager.prototype.getDisplayMode = function () {
        return this.displayMode;
    };

    InputManager.prototype.destroy = function () {
        if (this.mouseInterval) clearInterval(this.mouseInterval);
    };

    return InputManager;
})();
