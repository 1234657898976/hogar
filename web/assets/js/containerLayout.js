"use strict";

var ContainerLayout = (function () {
    function ContainerLayout(canvasA, canvasB, canvasC, container) {
        this.canvasA = canvasA;
        this.canvasB = canvasB;
        this.canvasC = canvasC;
        this.container = container;
        this.currentMode = 1;
        this.activeContainer = "A";
        this.resizeCallback = null;
    }

    ContainerLayout.prototype.setResizeCallback = function (cb) {
        this.resizeCallback = cb;
    };

    ContainerLayout.prototype.apply = function (mode, activeContainer) {
        this.currentMode = mode;
        this.activeContainer = activeContainer || this.activeContainer;
        switch (this.currentMode) {
            case 1: this._layoutSingle(); break;
            case 2: this._layoutSplit(); break;
            case 3: this._layoutStitched(); break;
        }
    };

    ContainerLayout.prototype._layoutSingle = function () {
        var sW = window.innerWidth;
        var sH = window.innerHeight;

        this._setCanvas(this.canvasC, { display: "none" });
        this._setCanvas(this.canvasA, {
            display: this.activeContainer === "A" ? "block" : "none",
            left: "0", top: "0",
            width: sW + "px", height: sH + "px",
            zIndex: this.activeContainer === "A" ? "3" : "2"
        });
        this._setCanvas(this.canvasB, {
            display: this.activeContainer === "B" ? "block" : "none",
            left: "0", top: "0",
            width: sW + "px", height: sH + "px",
            zIndex: this.activeContainer === "B" ? "3" : "2"
        });

        this._notifyResize({ a: { w: sW, h: sH }, b: { w: sW, h: sH }, c: null });
    };

    ContainerLayout.prototype._layoutSplit = function () {
        var sW = window.innerWidth;
        var sH = window.innerHeight;
        var halfW = Math.floor(sW / 2);

        this._setCanvas(this.canvasC, { display: "none" });
        this._setCanvas(this.canvasA, {
            display: "block",
            left: "0", top: "0",
            width: halfW + "px", height: sH + "px",
            zIndex: "2"
        });
        this._setCanvas(this.canvasB, {
            display: "block",
            left: halfW + "px", top: "0",
            width: (sW - halfW) + "px", height: sH + "px",
            zIndex: "2"
        });

        this._notifyResize({ a: { w: halfW, h: sH }, b: { w: sW - halfW, h: sH }, c: null });
    };

    ContainerLayout.prototype._layoutStitched = function () {
        var sW = window.innerWidth;
        var sH = window.innerHeight;

        this._setCanvas(this.canvasC, {
            display: "block",
            left: "0", top: "0",
            width: sW + "px", height: sH + "px",
            zIndex: "1"
        });
        this._setCanvas(this.canvasA, {
            display: "block",
            left: "0", top: "0",
            width: sW + "px", height: sH + "px",
            zIndex: this.activeContainer === "A" ? "3" : "2"
        });
        this._setCanvas(this.canvasB, {
            display: "block",
            left: "0", top: "0",
            width: sW + "px", height: sH + "px",
            zIndex: this.activeContainer === "B" ? "3" : "2"
        });

        this._notifyResize({ a: { w: sW, h: sH }, b: { w: sW, h: sH }, c: { w: sW, h: sH } });
    };

    ContainerLayout.prototype._notifyResize = function (dims) {
        if (this.resizeCallback) this.resizeCallback(dims);
    };

    ContainerLayout.prototype._setCanvas = function (canvas, style) {
        canvas.style.position = "absolute";
        if (style.display !== undefined) canvas.style.display = style.display;
        if (style.left !== undefined) canvas.style.left = style.left;
        if (style.top !== undefined) canvas.style.top = style.top;
        if (style.width !== undefined) canvas.style.width = style.width;
        if (style.height !== undefined) canvas.style.height = style.height;
        if (style.zIndex !== undefined) canvas.style.zIndex = style.zIndex;
    };

    ContainerLayout.prototype.computeGaps = function (cameraA, cameraB, screenW, screenH) {
        var worldHalfW_A = (screenW / 2) / cameraA.z;
        var worldHalfH_A = (screenH / 2) / cameraA.z;
        var worldHalfW_B = (screenW / 2) / cameraB.z;
        var worldHalfH_B = (screenH / 2) / cameraB.z;

        var aLeft = cameraA.x - worldHalfW_A;
        var aRight = cameraA.x + worldHalfW_A;
        var aTop = cameraA.y - worldHalfH_A;
        var aBottom = cameraA.y + worldHalfH_A;

        var bLeft = cameraB.x - worldHalfW_B;
        var bRight = cameraB.x + worldHalfW_B;
        var bTop = cameraB.y - worldHalfH_B;
        var bBottom = cameraB.y + worldHalfH_B;

        var screenLeft = aLeft;
        var screenRight = aRight;
        var screenTop = aTop;
        var screenBottom = aBottom;

        var coveredLeft = Math.min(aLeft, bLeft);
        var coveredRight = Math.max(aRight, bRight);
        var coveredTop = Math.min(aTop, bTop);
        var coveredBottom = Math.max(aBottom, bBottom);

        var gaps = [];

        if (coveredLeft > screenLeft) {
            gaps.push({ x: screenLeft, y: screenTop, w: coveredLeft - screenLeft, h: screenBottom - screenTop });
        }
        if (coveredRight < screenRight) {
            gaps.push({ x: coveredRight, y: screenTop, w: screenRight - coveredRight, h: screenBottom - screenTop });
        }
        if (coveredTop > screenTop) {
            gaps.push({
                x: Math.max(coveredLeft, screenLeft),
                y: screenTop,
                w: Math.min(coveredRight, screenRight) - Math.max(coveredLeft, screenLeft),
                h: coveredTop - screenTop
            });
        }
        if (coveredBottom < screenBottom) {
            gaps.push({
                x: Math.max(coveredLeft, screenLeft),
                y: coveredBottom,
                w: Math.min(coveredRight, screenRight) - Math.max(coveredLeft, screenLeft),
                h: screenBottom - coveredBottom
            });
        }

        return gaps;
    };

    ContainerLayout.prototype.getActiveContainer = function () {
        return this.activeContainer;
    };

    ContainerLayout.prototype.getMode = function () {
        return this.currentMode;
    };

    ContainerLayout.prototype.onResize = function () {
        this.apply(this.currentMode, this.activeContainer);
    };

    return ContainerLayout;
})();
