"use strict";

window.CLIENT_CONFIG = {
    mode3DefaultZoom: 0.1,
    mode3MinZoom: 0.00001,
    mode3MaxZoom: 5.0,
    mode3ZoomSensitivity: 0.98
};

var mainApp = (function () {
    var containerLayout = null;
    var containerManager = null;
    var inputManager = null;

    function init() {
        var canvasA = document.getElementById("canvasA");
        var canvasB = document.getElementById("canvasB");
        var canvasC = document.getElementById("canvasC");
        var container = document.getElementById("canvas-container");

        containerLayout = new ContainerLayout(canvasA, canvasB, canvasC, container);
        containerManager = new ContainerManager(containerLayout);
        inputManager = new InputManager(containerManager, containerLayout);

        window.containerManager = containerManager;
        window.inputManager = inputManager;

        containerLayout.apply(1, "A");
        inputManager.bind();

        window.addEventListener("resize", function () {
            containerManager.onResize();
        });

        containerManager.showOverlay();

        var _workersReady = false;

        function broadcastSettings(settings) {
            containerManager.getAllWorkers().forEach(function (w) {
                w.postMessage({ cmd: "setSettings", settings: settings });
            });
        }

        var SETTING_MAP = {
            setSkins:       function(a) { return { showSkins: a }; },
            setNames:       function(a) { return { showNames: a }; },
            setColors:      function(a) { return { showColor: !a }; },
            setMinimap:     function(a) { return { showMinimap: !a }; },
            setGrid:        function(a) { return { hideGrid: a }; },
            setFood:        function(a) { return { hideFood: a }; },
            setStats:       function(a) { return { hideStats: a }; },
            setShowMass:    function(a) { return { showMass: a }; },
            setDarkTheme:   function(a) { return { darkTheme: a }; },
            setCellBorder:  function(a) { return { cellBorders: a }; },
            setJelly:       function(a) { return { jellyPhysics: a }; },
            setTextOutline: function(a) { return { showTextOutline: a }; },
            setTransparency:function(a) { return { transparency: a }; },
            setMapBorders:  function(a) { return { mapBorders: a }; },
            setSectors:     function(a) { return { sectors: a }; },
            setCellPos:     function(a) { return { showPos: a }; }
        };

        var _pendingSettings = [];
        for (var name in SETTING_MAP) {
            (function(fn, key) {
                window[name] = function(arg) {
                    var s = fn(arg);
                    if (_workersReady) {
                        broadcastSettings(s);
                    } else {
                        _pendingSettings.push(s);
                    }
                };
            })(SETTING_MAP[name], name);
        }

        window.toggleAutoZoom = function(arg) {
            containerManager.autoZoomDisabled = !!arg;
            var enabled = !arg;
            if (_workersReady) {
                containerManager.getAllWorkers().forEach(function(w) {
                    w.postMessage({ cmd: "setAutoZoom", enabled: enabled });
                });
            }
        };

        window.setP2PEnabled = function (enabled) {
            var next = !!enabled;
            var prev = window.CLIENT_CONFIG.clientP2P !== false;
            window.CLIENT_CONFIG.clientP2P = next;
            if (_workersReady && prev !== next && containerManager.server) {
                var srv = containerManager.server;
                containerManager.getAllWorkers().forEach(function (w) {
                    w.postMessage({ cmd: "connect", server: { address: srv, engine: window.getServerEngine(srv), clientConfig: window.CLIENT_CONFIG } });
                });
            }
        };

        window.setRenderMode = function (mode) {
            var valid = (mode === "webgl2" || mode === "2d") ? mode : "auto";
            try { localStorage.setItem("agar2-render-mode", valid); } catch (e) {}
            window.location.reload();
        };

        window.setRenderScale = function (val) {
            var n = parseFloat(val);
            if (!(n === 0.5 || n === 0.75 || n === 1)) n = 1;
            window.CLIENT_CONFIG.renderScale = n;
            try { localStorage.setItem("agar2-render-scale", String(n)); } catch (e) {}
            if (_workersReady && containerManager && containerManager.setRenderScale) {
                containerManager.setRenderScale(n);
            }
        };

        window.setServer = function (arg) {
            var w = containerManager.getActiveWorker();
            if (w) w.postMessage({ cmd: "connect", server: { address: arg, engine: window.getServerEngine(arg), clientConfig: window.CLIENT_CONFIG } });
        };

        window.setChatHide = function (arg) {
            if (arg) $("#chat_textbox").hide();
            else $("#chat_textbox").show();
            broadcastSettings({ hideChat: arg });
        };

        window.spectate = function () {
            connectToSelected();
            containerManager.spectateA();
            containerManager.spectateB();
            containerManager.hideOverlay();
        };

        function buildPlayerName(container) {
            var skinId = container === "A" ? "skinA" : "skinB";
            var nameId = container === "A" ? "nameA" : "nameB";
            var skin = document.getElementById(skinId).value.trim();
            var name = document.getElementById(nameId).value.trim();
            return skin ? "<" + skin + ">" + name : name;
        }

        window.playActive = function () {
            connectToSelected();
            var active = containerManager.activeContainer;
            if (active === "A") containerManager.playA(buildPlayerName("A"));
            else containerManager.playB(buildPlayerName("B"));
            containerManager.hideOverlay();
        };

        window.playA = function () {
            connectToSelected();
            containerManager.playA(buildPlayerName("A"));
            containerManager.hideOverlay();
        };

        window.playB = function () {
            connectToSelected();
            containerManager.playB(buildPlayerName("B"));
            containerManager.hideOverlay();
        };

        function connectToSelected() {
            var server = document.getElementById("gamemode").value;
            if (!server || server === containerManager.server) return;
            containerManager.server = server;
            containerManager.getAllWorkers().forEach(function (w) {
                w.postMessage({ cmd: "connect", server: { address: server, engine: window.getServerEngine(server), clientConfig: window.CLIENT_CONFIG } });
            });
        }

        window.openSkinsList = function (target) {
            target = target || 'skinA';
            window._skinTarget = target;
            $("#inPageModal").modal("show");
            if ($("#inPageModalTitle").text() === "Skins") return;
            $.get("include/gallery.php?target=" + target).then(function (data) {
                $("#inPageModalTitle").text("Skins");
                $("#inPageModalBody").html(data);
            });
        };

        function isSkinUrl(val) {
            return /^https?:\/\/.+/i.test(val) || /^data:image\//i.test(val);
        }

        function updateSkinPreview(inputEl, previewEl) {
            var val = inputEl.value.trim();
            if (val) {
                var url = isSkinUrl(val) ? ("/skin-fetch?url=" + encodeURIComponent(val)) : ("/skins/" + val + ".png");
                previewEl.style.backgroundImage = "url('" + url.replace(/'/g, "%27") + "')";
                previewEl.style.backgroundColor = "transparent";
            } else {
                previewEl.style.backgroundImage = "none";
                previewEl.style.backgroundColor = "#eee";
            }
        }

        var skinInputA = document.getElementById("skinA");
        var skinInputB = document.getElementById("skinB");
        var previewA = document.getElementById("skin-preview-a");
        var previewB = document.getElementById("skin-preview-b");

        if (skinInputA && previewA) {
            skinInputA.addEventListener("input", function () { updateSkinPreview(skinInputA, previewA); });
            updateSkinPreview(skinInputA, previewA);
        }
        if (skinInputB && previewB) {
            skinInputB.addEventListener("input", function () { updateSkinPreview(skinInputB, previewB); });
            updateSkinPreview(skinInputB, previewB);
        }

        window.updateSkinPreviewById = function (inputId) {
            var inputEl = document.getElementById(inputId);
            var previewId = inputId === "skinA" ? "skin-preview-a" : "skin-preview-b";
            var previewEl = document.getElementById(previewId);
            if (inputEl && previewEl) updateSkinPreview(inputEl, previewEl);
        };

        var ringWidthSlider = document.getElementById("ringWidth");
        var ringWidthDisplay = document.getElementById("ringWidthValue");
        if (ringWidthSlider && ringWidthDisplay) {
            ringWidthSlider.addEventListener("input", function () {
                ringWidthDisplay.textContent = ringWidthSlider.value + "%";
            });
        }

        var gifSpeedSlider = document.getElementById("gifSpeed");
        var gifSpeedDisplay = document.getElementById("gifSpeedValue");
        var gifFreezeCheckbox = document.getElementById("gifFreezeFirstFrame");
        if (gifSpeedSlider) {
            try {
                var savedSpeed = localStorage.getItem("gif-speed");
                if (savedSpeed) {
                    gifSpeedSlider.value = savedSpeed;
                }
            } catch (e) {}
            if (gifSpeedDisplay) gifSpeedDisplay.textContent = parseFloat(gifSpeedSlider.value).toFixed(1);
            gifSpeedSlider.addEventListener("input", function () {
                if (gifSpeedDisplay) gifSpeedDisplay.textContent = parseFloat(gifSpeedSlider.value).toFixed(1);
                try { localStorage.setItem("gif-speed", gifSpeedSlider.value); } catch (e) {}
                broadcastGifSettings();
            });
        }
        if (gifFreezeCheckbox) {
            try {
                var savedFreeze = localStorage.getItem("gif-freeze-first");
                if (savedFreeze === "true") gifFreezeCheckbox.checked = true;
            } catch (e) {}
            gifFreezeCheckbox.addEventListener("change", function () {
                try { localStorage.setItem("gif-freeze-first", gifFreezeCheckbox.checked ? "true" : "false"); } catch (e) {}
                broadcastGifSettings();
            });
        }

        function broadcastGifSettings() {
            if (!_workersReady) { return; }
            var speed = parseFloat(gifSpeedSlider ? gifSpeedSlider.value : "1") || 1;
            speed = Math.max(0.1, Math.min(5, speed));
            var freeze = gifFreezeCheckbox ? !!gifFreezeCheckbox.checked : false;
            containerManager.getAllWorkers().forEach(function (w) {
                w.postMessage({ cmd: "setGifSettings", speed: speed, freezeFirst: freeze });
            });
        }

        containerManager.onDeathChange = function () {
            if (inputManager) inputManager._updateIndicator();
        };

        var _colorState = "";
        var _gifState = "";
        var _colorInterval = setInterval(function () {
            var lbColor = $("#lbColor").val() || "";
            var nameColor = $("#nameColor").val() || "";
            var cellBorderColor = $("#cellBorderColor").val() || "";
            var soundsVolume = $("#soundsVolume").val() || "0.5";
            var ringColorActive = $("#ringColorActive").val() || "FF0000";
            var ringColorInactive = $("#ringColorInactive").val() || "0088FF";
            var ringWidthVal = $("#ringWidth").val() || "6";
            var newState = lbColor + "|" + nameColor + "|" + cellBorderColor + "|" + soundsVolume
                         + "|" + ringColorActive + "|" + ringColorInactive + "|" + ringWidthVal;
            if (newState !== _colorState) {
                _colorState = newState;
                containerManager.getAllWorkers().forEach(function (w) {
                    w.postMessage({
                        cmd: "setColors",
                        lbColor: lbColor,
                        nameColor: nameColor,
                        cellBorderColor: cellBorderColor,
                        soundsVolume: soundsVolume
                    });
                });
                containerManager._updateContainerRing();
            }
            var gifSpeedVal = gifSpeedSlider ? gifSpeedSlider.value : "1";
            var gifFreezeVal = gifFreezeCheckbox ? (gifFreezeCheckbox.checked ? "1" : "0") : "0";
            var newGifState = gifSpeedVal + "|" + gifFreezeVal;
            if (newGifState !== _gifState) {
                _gifState = newGifState;
                var sp = parseFloat(gifSpeedVal) || 1;
                sp = Math.max(0.1, Math.min(5, sp));
                containerManager.getAllWorkers().forEach(function (w) {
                    w.postMessage({ cmd: "setGifSettings", speed: sp, freezeFirst: gifFreezeVal === "1" });
                });
            }
        }, 1000);

        Promise.resolve(window.SERVERS_READY).then(function () {
            try {
                var savedRM = localStorage.getItem("agar2-render-mode");
                var rm = (savedRM === "webgl2" || savedRM === "2d") ? savedRM : "auto";
                window.CLIENT_CONFIG.renderMode = rm;
                $("#renderMode").val(rm);
            } catch (e) {
                window.CLIENT_CONFIG.renderMode = "auto";
            }
            try {
                var savedRS = parseFloat(localStorage.getItem("agar2-render-scale"));
                var rs = (savedRS === 0.5 || savedRS === 0.75 || savedRS === 1) ? savedRS : 1;
                window.CLIENT_CONFIG.renderScale = rs;
                $("#renderScale").val(String(rs));
            } catch (e) {
                window.CLIENT_CONFIG.renderScale = 1;
            }
            try {
                var savedP2P = localStorage.getItem("checkbox-20");
                if (savedP2P === "false") {
                    window.CLIENT_CONFIG.clientP2P = false;
                    $("#p2pToggle").prop("checked", false);
                } else {
                    window.CLIENT_CONFIG.clientP2P = true;
                }
            } catch (e) {}
            var server = document.getElementById("gamemode").value || (window.GAME_SERVERS && window.GAME_SERVERS[0] ? window.GAME_SERVERS[0].address : "");
            containerManager.spawn(canvasA, canvasB, canvasC, server, server);

            _workersReady = true;

            for (var i = 0; i < _pendingSettings.length; i++) {
                broadcastSettings(_pendingSettings[i]);
            }
            _pendingSettings = null;

            if ($("#noAutoZoom").is(":checked")) {
                window.toggleAutoZoom(true);
            }

            containerManager.initLocalStorage();

            document.getElementById("gamemode").addEventListener("change", function () {
                var newServer = this.value;
                if (!newServer || newServer === containerManager.server) return;
                containerManager.server = newServer;
                containerManager.getAllWorkers().forEach(function (w) {
                    w.postMessage({ cmd: "connect", server: { address: newServer, engine: window.getServerEngine(newServer), clientConfig: window.CLIENT_CONFIG } });
                });
            });
        });
    }

    function loadConfigAndInit() {
        fetch('/clientconfig')
            .then(function (r) { return r.json(); })
            .then(function (cfg) {
                Object.assign(window.CLIENT_CONFIG, cfg);
                init();
            })
            .catch(function () {
                init();
            });
    }

    window.onload = loadConfigAndInit;

    return {
        getContainerManager: function () { return containerManager; },
        getInputManager: function () { return inputManager; },
        getContainerLayout: function () { return containerLayout; }
    };
})();
