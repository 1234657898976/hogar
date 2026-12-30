"use strict";

// Zero-dependency Worker-compatible WebGL2 instanced renderer for AGAR2 V2.
// Capable of drawing 10,000-65,000 simultaneous objects at 60+ FPS with SDF AA.
var WebGLRenderer = (function () {
    const FLOATS_PER_INST = 12; // geom(4) + fill(4) + strokeAndFlags(4)
    const INITIAL_CAPACITY = 4096;
    const MAX_TEX_CACHE = 256;
    const MAX_TEXT_CACHE = 300;

    function compileShader(gl, type, src) {
        const sh = gl.createShader(type);
        gl.shaderSource(sh, src);
        gl.compileShader(sh);
        if (!gl.getShaderParameter(sh, gl.COMPILE_STATUS)) {
            const log = gl.getShaderInfoLog(sh) || "shader compile error";
            gl.deleteShader(sh);
            throw new Error(log);
        }
        return sh;
    }

    function createProgram(gl, vsSrc, fsSrc) {
        const vs = compileShader(gl, gl.VERTEX_SHADER, vsSrc);
        const fs = compileShader(gl, gl.FRAGMENT_SHADER, fsSrc);
        const prog = gl.createProgram();
        gl.attachShader(prog, vs);
        gl.attachShader(prog, fs);
        gl.linkProgram(prog);
        gl.deleteShader(vs);
        gl.deleteShader(fs);
        if (!gl.getProgramParameter(prog, gl.LINK_STATUS)) {
            const log = gl.getProgramInfoLog(prog) || "program link error";
            gl.deleteProgram(prog);
            throw new Error(log);
        }
        return prog;
    }

    const GRID_VS = `#version 300 es
    out vec2 vScreen;
    uniform vec2 uResolution;
    void main() {
        vec2 p = vec2((gl_VertexID == 1) ? 3.0 : -1.0, (gl_VertexID == 2) ? 3.0 : -1.0);
        gl_Position = vec4(p, 0.0, 1.0);
        vScreen = vec2((p.x * 0.5 + 0.5) * uResolution.x, (0.5 - p.y * 0.5) * uResolution.y);
    }`;

    const GRID_FS = `#version 300 es
    precision highp float;
    in vec2 vScreen;
    uniform vec2 uResolution;
    uniform vec2 uCam;
    uniform float uZoom;
    uniform vec2 uOffset;
    uniform vec3 uColor;
    uniform float uAlpha;
    out vec4 outColor;
    void main() {
        vec2 world = (vScreen - uResolution * 0.5 - uOffset) / uZoom + uCam;
        float stepSize = 50.0;
        if (stepSize * uZoom < 14.0) stepSize = 100.0;
        if (stepSize * uZoom < 14.0) stepSize = 200.0;
        if (stepSize * uZoom < 14.0) stepSize = 400.0;
        float cellPx = stepSize * uZoom;
        float fade = smoothstep(4.0, 10.0, cellPx);
        vec2 g = abs(fract(world / stepSize + 0.5) - 0.5) * cellPx;
        float line = min(g.x, g.y);
        float a = (1.0 - smoothstep(0.0, 0.9, line)) * uAlpha * fade;
        if (a <= 0.005) discard;
        outColor = vec4(uColor * a, a);
    }`;

    const CIRCLE_VS = `#version 300 es
    layout(location = 0) in vec4 aGeom;   // x, y, radius, borderWidth
    layout(location = 1) in vec4 aFill;   // r, g, b, alpha
    layout(location = 2) in vec4 aStroke; // sr, sg, sb, flags (0=circle,1=jagged,2=ring)
    uniform vec2 uResolution;
    uniform vec2 uCam;
    uniform float uZoom;
    uniform vec2 uOffset;
    out vec2 vLocal;
    out float vRadius;
    out float vBorder;
    out vec4 vFill;
    out vec3 vStroke;
    out float vFlags;
    void main() {
        vec2 corners[4] = vec2[4](
            vec2(-1.0, -1.0),
            vec2( 1.0, -1.0),
            vec2(-1.0,  1.0),
            vec2( 1.0,  1.0)
        );
        vec2 c = corners[gl_VertexID];
        float extra = (aStroke.w > 0.5 && aStroke.w < 1.5) ? 5.0 : 0.0;
        float rOuter = aGeom.z + aGeom.w * 0.5 + extra + (2.0 / max(uZoom, 0.0001));
        vec2 world = aGeom.xy + c * rOuter;
        vec2 screen = (world - uCam) * uZoom + uResolution * 0.5 + uOffset;
        vec2 ndc = vec2(screen.x / uResolution.x * 2.0 - 1.0, 1.0 - screen.y / uResolution.y * 2.0);
        gl_Position = vec4(ndc, 0.0, 1.0);
        vLocal = c * rOuter;
        vRadius = aGeom.z;
        vBorder = aGeom.w;
        vFill = aFill;
        vStroke = aStroke.rgb;
        vFlags = aStroke.w;
    }`;

    const CIRCLE_FS = `#version 300 es
    precision highp float;
    in vec2 vLocal;
    in float vRadius;
    in float vBorder;
    in vec4 vFill;
    in vec3 vStroke;
    in float vFlags;
    out vec4 outColor;
    void main() {
        float dist = length(vLocal);
        float effR = vRadius;
        if (vFlags > 0.5 && vFlags < 1.5) {
            float teeth = clamp(floor(vRadius * 0.25), 16.0, 36.0);
            float ang = atan(vLocal.y, vLocal.x);
            float phase = fract((ang + 3.14159265) * teeth / 6.2831853);
            float tri = abs(phase * 2.0 - 1.0);
            effR = mix(vRadius - 3.0, vRadius + 3.0, tri);
        }
        float aa = max(fwidth(dist), 0.75);
        if (vFlags > 1.5) {
            // Hollow ring (Mode 3 active/inactive indicator)
            float inner = max(0.0, vRadius - vBorder);
            float outerMask = 1.0 - smoothstep(vRadius - aa, vRadius + aa, dist);
            float innerMask = smoothstep(inner - aa, inner + aa, dist);
            float a = outerMask * innerMask * vFill.a;
            if (a <= 0.004) discard;
            outColor = vec4(vStroke * a, a);
            return;
        }
        float halfB = vBorder * 0.5;
        float outerEdge = effR + halfB;
        float outerAlpha = 1.0 - smoothstep(outerEdge - aa, outerEdge + aa, dist);
        if (outerAlpha <= 0.004) discard;
        float finalA = outerAlpha * vFill.a;
        if (vBorder > 0.0) {
            float fillEdge = effR - halfB;
            float fillT = 1.0 - smoothstep(fillEdge - aa, fillEdge + aa, dist);
            vec3 col = mix(vStroke, vFill.rgb, fillT);
            outColor = vec4(col * finalA, finalA);
        } else {
            outColor = vec4(vFill.rgb * finalA, finalA);
        }
    }`;

    const SKIN_VS = `#version 300 es
    uniform vec2 uResolution;
    uniform vec2 uCam;
    uniform float uZoom;
    uniform vec2 uOffset;
    uniform vec4 uRect; // cx, cy, radius, borderWidth
    out vec2 vUv;
    out vec2 vLocal;
    void main() {
        vec2 corners[4] = vec2[4](
            vec2(-1.0, -1.0),
            vec2( 1.0, -1.0),
            vec2(-1.0,  1.0),
            vec2( 1.0,  1.0)
        );
        vec2 c = corners[gl_VertexID];
        float rOuter = uRect.z + uRect.w * 0.5 + (2.0 / max(uZoom, 0.0001));
        vec2 world = uRect.xy + c * rOuter;
        vec2 screen = (world - uCam) * uZoom + uResolution * 0.5 + uOffset;
        vec2 ndc = vec2(screen.x / uResolution.x * 2.0 - 1.0, 1.0 - screen.y / uResolution.y * 2.0);
        gl_Position = vec4(ndc, 0.0, 1.0);
        vLocal = c * rOuter;
        vUv = (vLocal / max(uRect.z, 0.001)) * 0.5 + 0.5;
    }`;

    const SKIN_FS = `#version 300 es
    precision highp float;
    in vec2 vUv;
    in vec2 vLocal;
    uniform sampler2D uTex;
    uniform float uRadius;
    uniform float uBorder;
    uniform vec3 uFill;
    uniform vec3 uStroke;
    uniform float uAlpha;
    out vec4 outColor;
    void main() {
        float dist = length(vLocal);
        float aa = max(fwidth(dist), 0.75);
        float outerEdge = uRadius + uBorder * 0.5;
        float outerAlpha = 1.0 - smoothstep(outerEdge - aa, outerEdge + aa, dist);
        if (outerAlpha <= 0.004) discard;
        vec4 tex = texture(uTex, clamp(vUv, 0.0, 1.0));
        vec3 bodyRgb = tex.rgb + uFill * (1.0 - tex.a);
        float finalA = outerAlpha * uAlpha;
        if (uBorder > 0.0) {
            float fillEdge = uRadius - uBorder * 0.5;
            float fillT = 1.0 - smoothstep(fillEdge - aa, fillEdge + aa, dist);
            vec3 col = mix(uStroke, bodyRgb, fillT);
            outColor = vec4(col * finalA, finalA);
        } else {
            outColor = vec4(bodyRgb * finalA, finalA);
        }
    }`;

    const QUAD_VS = `#version 300 es
    uniform vec2 uResolution;
    uniform vec4 uRect; // x, y, w, h
    uniform vec2 uCam;
    uniform float uZoom;
    uniform vec2 uOffset;
    uniform float uWorldSpace;
    out vec2 vUv;
    void main() {
        vec2 corners[4] = vec2[4](
            vec2(0.0, 0.0),
            vec2(1.0, 0.0),
            vec2(0.0, 1.0),
            vec2(1.0, 1.0)
        );
        vec2 c = corners[gl_VertexID];
        vec2 pos = uRect.xy + c * uRect.zw;
        vec2 screen = uWorldSpace > 0.5
            ? ((pos - uCam) * uZoom + uResolution * 0.5 + uOffset)
            : pos;
        vec2 ndc = vec2(screen.x / uResolution.x * 2.0 - 1.0, 1.0 - screen.y / uResolution.y * 2.0);
        gl_Position = vec4(ndc, 0.0, 1.0);
        vUv = c;
    }`;

    const QUAD_FS = `#version 300 es
    precision highp float;
    in vec2 vUv;
    uniform sampler2D uTex;
    uniform vec4 uColor;
    uniform float uUseTex;
    out vec4 outColor;
    void main() {
        if (uUseTex > 0.5) {
            vec4 t = texture(uTex, vUv);
            outColor = t * uColor.a;
        } else {
            outColor = vec4(uColor.rgb * uColor.a, uColor.a);
        }
    }`;

    function createRectTex(gl, src, clamp, useMipmap) {
        const tex = gl.createTexture();
        gl.bindTexture(gl.TEXTURE_2D, tex);
        gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, useMipmap ? gl.LINEAR_MIPMAP_LINEAR : gl.LINEAR);
        gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
        gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, clamp ? gl.CLAMP_TO_EDGE : gl.REPEAT);
        gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, clamp ? gl.CLAMP_TO_EDGE : gl.REPEAT);
        gl.pixelStorei(gl.UNPACK_PREMULTIPLY_ALPHA_WEBGL, true);
        gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, src);
        if (useMipmap) {
            gl.generateMipmap(gl.TEXTURE_2D);
        }
        return tex;
    }

    class Renderer {
        constructor(canvas, gl) {
            this.canvas = canvas;
            this.gl = gl;
            this.width = canvas.width || 1;
            this.height = canvas.height || 1;
            this.camX = 0;
            this.camY = 0;
            this.zoom = 1;
            this.offsetX = 0;
            this.offsetY = 0;

            this.gridProg = createProgram(gl, GRID_VS, GRID_FS);
            this.circleProg = createProgram(gl, CIRCLE_VS, CIRCLE_FS);
            this.skinProg = createProgram(gl, SKIN_VS, SKIN_FS);
            this.quadProg = createProgram(gl, QUAD_VS, QUAD_FS);

            this.gridLoc = {
                res: gl.getUniformLocation(this.gridProg, "uResolution"),
                cam: gl.getUniformLocation(this.gridProg, "uCam"),
                zoom: gl.getUniformLocation(this.gridProg, "uZoom"),
                off: gl.getUniformLocation(this.gridProg, "uOffset"),
                col: gl.getUniformLocation(this.gridProg, "uColor"),
                alpha: gl.getUniformLocation(this.gridProg, "uAlpha"),
            };
            this.circleLoc = {
                res: gl.getUniformLocation(this.circleProg, "uResolution"),
                cam: gl.getUniformLocation(this.circleProg, "uCam"),
                zoom: gl.getUniformLocation(this.circleProg, "uZoom"),
                off: gl.getUniformLocation(this.circleProg, "uOffset"),
            };
            this.skinLoc = {
                res: gl.getUniformLocation(this.skinProg, "uResolution"),
                cam: gl.getUniformLocation(this.skinProg, "uCam"),
                zoom: gl.getUniformLocation(this.skinProg, "uZoom"),
                off: gl.getUniformLocation(this.skinProg, "uOffset"),
                rect: gl.getUniformLocation(this.skinProg, "uRect"),
                tex: gl.getUniformLocation(this.skinProg, "uTex"),
                radius: gl.getUniformLocation(this.skinProg, "uRadius"),
                border: gl.getUniformLocation(this.skinProg, "uBorder"),
                fill: gl.getUniformLocation(this.skinProg, "uFill"),
                stroke: gl.getUniformLocation(this.skinProg, "uStroke"),
                alpha: gl.getUniformLocation(this.skinProg, "uAlpha"),
            };
            this.quadLoc = {
                res: gl.getUniformLocation(this.quadProg, "uResolution"),
                rect: gl.getUniformLocation(this.quadProg, "uRect"),
                cam: gl.getUniformLocation(this.quadProg, "uCam"),
                zoom: gl.getUniformLocation(this.quadProg, "uZoom"),
                off: gl.getUniformLocation(this.quadProg, "uOffset"),
                world: gl.getUniformLocation(this.quadProg, "uWorldSpace"),
                tex: gl.getUniformLocation(this.quadProg, "uTex"),
                col: gl.getUniformLocation(this.quadProg, "uColor"),
                useTex: gl.getUniformLocation(this.quadProg, "uUseTex"),
            };

            this.emptyVao = gl.createVertexArray();
            this.circleVao = gl.createVertexArray();
            this.instCap = INITIAL_CAPACITY;
            this.instData = new Float32Array(this.instCap * FLOATS_PER_INST);
            this.instCount = 0;
            this.instBuf = gl.createBuffer();

            gl.bindVertexArray(this.circleVao);
            gl.bindBuffer(gl.ARRAY_BUFFER, this.instBuf);
            gl.bufferData(gl.ARRAY_BUFFER, this.instData.byteLength, gl.DYNAMIC_DRAW);
            const stride = FLOATS_PER_INST * 4;
            for (let i = 0; i < 3; i++) {
                gl.enableVertexAttribArray(i);
                gl.vertexAttribPointer(i, 4, gl.FLOAT, false, stride, i * 16);
                gl.vertexAttribDivisor(i, 1);
            }
            gl.bindVertexArray(null);

            this.skinTextures = new Map();
            this.textTextures = new Map();
            this.uiTextures = new Map();
            this.sectorLabelTex = null;
            this.sectorLabelKey = "";

            gl.disable(gl.DEPTH_TEST);
            gl.enable(gl.BLEND);
            gl.blendFunc(gl.ONE, gl.ONE_MINUS_SRC_ALPHA);
        }

        resize(w, h) {
            this.width = Math.max(1, w | 0);
            this.height = Math.max(1, h | 0);
            this.canvas.width = this.width;
            this.canvas.height = this.height;
            this.gl.viewport(0, 0, this.width, this.height);
        }

        clearTransparent() {
            const gl = this.gl;
            gl.viewport(0, 0, this.width, this.height);
            gl.clearColor(0, 0, 0, 0);
            gl.clear(gl.COLOR_BUFFER_BIT);
        }

        beginFrame(camX, camY, zoom, offsetX, offsetY, transparentBg, darkTheme, drawBg, hideGrid) {
            const gl = this.gl;
            this.camX = camX;
            this.camY = camY;
            this.zoom = Math.max(zoom, 0.00001);
            this.offsetX = offsetX || 0;
            this.offsetY = offsetY || 0;
            this.instCount = 0;

            gl.viewport(0, 0, this.width, this.height);
            if (transparentBg) {
                gl.clearColor(0, 0, 0, 0);
            } else if (darkTheme) {
                gl.clearColor(0.0667, 0.0667, 0.0667, 1.0); // #111
            } else {
                gl.clearColor(0.949, 0.984, 1.0, 1.0); // #F2FBFF
            }
            gl.clear(gl.COLOR_BUFFER_BIT);

            if (drawBg && !hideGrid) {
                gl.useProgram(this.gridProg);
                gl.uniform2f(this.gridLoc.res, this.width, this.height);
                gl.uniform2f(this.gridLoc.cam, this.camX, this.camY);
                gl.uniform1f(this.gridLoc.zoom, this.zoom);
                gl.uniform2f(this.gridLoc.off, this.offsetX, this.offsetY);
                if (darkTheme) gl.uniform3f(this.gridLoc.col, 0.667, 0.667, 0.667);
                else gl.uniform3f(this.gridLoc.col, 0.0, 0.0, 0.0);
                gl.uniform1f(this.gridLoc.alpha, darkTheme ? 0.24 : 0.18);
                gl.bindVertexArray(this.emptyVao);
                gl.drawArrays(gl.TRIANGLES, 0, 3);
            }
        }

        _drawSolidQuad(x, y, w, h, r, g, b, a, worldSpace) {
            const gl = this.gl;
            gl.useProgram(this.quadProg);
            gl.uniform2f(this.quadLoc.res, this.width, this.height);
            gl.uniform4f(this.quadLoc.rect, x, y, w, h);
            gl.uniform2f(this.quadLoc.cam, this.camX, this.camY);
            gl.uniform1f(this.quadLoc.zoom, this.zoom);
            gl.uniform2f(this.quadLoc.off, this.offsetX, this.offsetY);
            gl.uniform1f(this.quadLoc.world, worldSpace ? 1.0 : 0.0);
            gl.uniform4f(this.quadLoc.col, r, g, b, a);
            gl.uniform1f(this.quadLoc.useTex, 0.0);
            gl.bindVertexArray(this.emptyVao);
            gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
        }

        drawBorders(border) {
            const lw = Math.max(20, 2 / this.zoom);
            const h = lw * 0.5;
            const l = border.left, r = border.right, t = border.top, b = border.bottom;
            this._drawSolidQuad(l - h, t - h, (r - l) + lw, lw, 1, 0, 0, 1, true);
            this._drawSolidQuad(l - h, b - h, (r - l) + lw, lw, 1, 0, 0, 1, true);
            this._drawSolidQuad(l - h, t - h, lw, (b - t) + lw, 1, 0, 0, 1, true);
            this._drawSolidQuad(r - h, t - h, lw, (b - t) + lw, 1, 0, 0, 1, true);
        }

        _ensureSectorTex(letter) {
            if (!this._sectorTexMap) this._sectorTexMap = new Map();
            let tex = this._sectorTexMap.get(letter);
            if (tex) return tex;
            const cv = new OffscreenCanvas(512, 512);
            const c = cv.getContext("2d");
            c.textAlign = "center";
            c.textBaseline = "middle";
            c.font = "300px Russo One";
            c.fillStyle = "#1A1A1A";
            c.fillText(letter, 256, 268);
            tex = createRectTex(this.gl, cv, true, true);
            this._sectorTexMap.set(letter, tex);
            return tex;
        }

        drawSectors(border, vMinX, vMaxX, vMinY, vMaxY) {
            const x = border.left + 65;
            const y = border.top + 65;
            const w = (border.right - border.left - 130) / 5;
            const h = (border.bottom - border.top - 130) / 5;
            if (w <= 0 || h <= 0) return;
            const letters = "ABCDE";
            const jStart = Math.max(0, Math.floor((vMinX - x) / w));
            const jEnd = Math.min(4, Math.floor((vMaxX - x) / w));
            const iStart = Math.max(0, Math.floor((vMinY - y) / h));
            const iEnd = Math.min(4, Math.floor((vMaxY - y) / h));
            if (jStart > jEnd || iStart > iEnd) return;

            const gl = this.gl;
            gl.useProgram(this.quadProg);
            gl.uniform2f(this.quadLoc.res, this.width, this.height);
            gl.uniform2f(this.quadLoc.cam, this.camX, this.camY);
            gl.uniform1f(this.quadLoc.zoom, this.zoom);
            gl.uniform2f(this.quadLoc.off, this.offsetX, this.offsetY);
            gl.uniform1f(this.quadLoc.world, 1.0);
            gl.uniform1f(this.quadLoc.useTex, 1.0);
            gl.uniform4f(this.quadLoc.col, 1, 1, 1, 1);
            gl.activeTexture(gl.TEXTURE0);
            gl.uniform1i(this.quadLoc.tex, 0);
            gl.bindVertexArray(this.emptyVao);

            for (let j = jStart; j <= jEnd; j++) {
                for (let i = iStart; i <= iEnd; i++) {
                    const label = letters[j] + (i + 1);
                    const tex = this._ensureSectorTex(label);
                    gl.bindTexture(gl.TEXTURE_2D, tex);
                    const sz = Math.min(w, h) * 0.85;
                    gl.uniform4f(this.quadLoc.rect, x + w * j + (w - sz) * 0.5, y + h * i + (h - sz) * 0.5, sz, sz);
                    gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
                }
            }
            const lw = 100;
            const hl = lw * 0.5;
            const cr = 0x1A / 255;
            for (let j = jStart; j <= jEnd + 1; j++) {
                const bx = x + w * j;
                this._drawSolidQuad(bx - hl, y + h * iStart - hl, lw, h * (iEnd - iStart + 1) + lw, cr, cr, cr, 1, true);
            }
            for (let i = iStart; i <= iEnd + 1; i++) {
                const by = y + h * i;
                this._drawSolidQuad(x + w * jStart - hl, by - hl, w * (jEnd - jStart + 1) + lw, lw, cr, cr, cr, 1, true);
            }
        }

        _growInstBuffer(needed) {
            let cap = this.instCap;
            while (cap < needed) cap *= 2;
            const next = new Float32Array(cap * FLOATS_PER_INST);
            next.set(this.instData.subarray(0, this.instCount * FLOATS_PER_INST));
            this.instData = next;
            this.instCap = cap;
            const gl = this.gl;
            gl.bindBuffer(gl.ARRAY_BUFFER, this.instBuf);
            gl.bufferData(gl.ARRAY_BUFFER, next.byteLength, gl.DYNAMIC_DRAW);
        }

        pushCircle(x, y, radius, borderWidth, fr, fg, fb, alpha, sr, sg, sb, flags) {
            if (this.instCount >= this.instCap) {
                this._growInstBuffer(this.instCount + 1);
            }
            const o = this.instCount * FLOATS_PER_INST;
            const d = this.instData;
            d[o] = x;
            d[o + 1] = y;
            d[o + 2] = radius;
            d[o + 3] = borderWidth;
            d[o + 4] = fr;
            d[o + 5] = fg;
            d[o + 6] = fb;
            d[o + 7] = alpha;
            d[o + 8] = sr;
            d[o + 9] = sg;
            d[o + 10] = sb;
            d[o + 11] = flags;
            this.instCount++;
        }

        flushCircleBatch() {
            if (this.instCount === 0) return;
            const gl = this.gl;
            gl.useProgram(this.circleProg);
            gl.uniform2f(this.circleLoc.res, this.width, this.height);
            gl.uniform2f(this.circleLoc.cam, this.camX, this.camY);
            gl.uniform1f(this.circleLoc.zoom, this.zoom);
            gl.uniform2f(this.circleLoc.off, this.offsetX, this.offsetY);
            gl.bindVertexArray(this.circleVao);
            gl.bindBuffer(gl.ARRAY_BUFFER, this.instBuf);
            gl.bufferSubData(gl.ARRAY_BUFFER, 0, this.instData.subarray(0, this.instCount * FLOATS_PER_INST));
            gl.drawArraysInstanced(gl.TRIANGLE_STRIP, 0, 4, this.instCount);
            this.instCount = 0;
        }

        _getOrUploadTex(map, maxSize, key, source, gen, useMipmap) {
            let entry = map.get(key);
            if (entry) {
                if (gen === undefined || entry.gen === gen) {
                    map.delete(key);
                    map.set(key, entry);
                    return entry.tex;
                }
                this.gl.bindTexture(this.gl.TEXTURE_2D, entry.tex);
                this.gl.pixelStorei(this.gl.UNPACK_PREMULTIPLY_ALPHA_WEBGL, true);
                this.gl.texImage2D(this.gl.TEXTURE_2D, 0, this.gl.RGBA, this.gl.RGBA, this.gl.UNSIGNED_BYTE, source);
                if (useMipmap) {
                    this.gl.generateMipmap(this.gl.TEXTURE_2D);
                }
                entry.gen = gen;
                return entry.tex;
            }
            const tex = createRectTex(this.gl, source, true, !!useMipmap);
            map.set(key, { tex, gen });
            if (map.size > maxSize) {
                const oldestKey = map.keys().next().value;
                const old = map.get(oldestKey);
                if (old && old.tex) this.gl.deleteTexture(old.tex);
                map.delete(oldestKey);
            }
            return tex;
        }

        drawSkinCircle(bmp, key, x, y, radius, borderWidth, fr, fg, fb, sr, sg, sb, alpha) {
            const gl = this.gl;
            const tex = this._getOrUploadTex(this.skinTextures, MAX_TEX_CACHE, key, bmp, undefined, true);
            gl.useProgram(this.skinProg);
            gl.uniform2f(this.skinLoc.res, this.width, this.height);
            gl.uniform2f(this.skinLoc.cam, this.camX, this.camY);
            gl.uniform1f(this.skinLoc.zoom, this.zoom);
            gl.uniform2f(this.skinLoc.off, this.offsetX, this.offsetY);
            gl.uniform4f(this.skinLoc.rect, x, y, radius, borderWidth);
            gl.uniform1f(this.skinLoc.radius, radius);
            gl.uniform1f(this.skinLoc.border, borderWidth);
            gl.uniform3f(this.skinLoc.fill, fr, fg, fb);
            gl.uniform3f(this.skinLoc.stroke, sr, sg, sb);
            gl.uniform1f(this.skinLoc.alpha, alpha);
            gl.activeTexture(gl.TEXTURE0);
            gl.bindTexture(gl.TEXTURE_2D, tex);
            gl.uniform1i(this.skinLoc.tex, 0);
            gl.bindVertexArray(this.emptyVao);
            gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
        }

        drawWorldTexture(canvas, key, gen, x, y, w, h, alpha) {
            if (!canvas || canvas.width <= 0 || canvas.height <= 0) return;
            const gl = this.gl;
            const tex = this._getOrUploadTex(this.textTextures, MAX_TEXT_CACHE, key, canvas, gen, true);
            gl.useProgram(this.quadProg);
            gl.uniform2f(this.quadLoc.res, this.width, this.height);
            gl.uniform4f(this.quadLoc.rect, x, y, w, h);
            gl.uniform2f(this.quadLoc.cam, this.camX, this.camY);
            gl.uniform1f(this.quadLoc.zoom, this.zoom);
            gl.uniform2f(this.quadLoc.off, this.offsetX, this.offsetY);
            gl.uniform1f(this.quadLoc.world, 1.0);
            gl.uniform4f(this.quadLoc.col, 1, 1, 1, alpha !== undefined ? alpha : 1);
            gl.uniform1f(this.quadLoc.useTex, 1.0);
            gl.activeTexture(gl.TEXTURE0);
            gl.bindTexture(gl.TEXTURE_2D, tex);
            gl.uniform1i(this.quadLoc.tex, 0);
            gl.bindVertexArray(this.emptyVao);
            gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
        }

        drawScreenTexture(canvas, key, gen, x, y, w, h, alpha) {
            if (!canvas || canvas.width <= 0 || canvas.height <= 0) return;
            const gl = this.gl;
            const tex = this._getOrUploadTex(this.uiTextures, 16, key, canvas, gen, false);
            gl.useProgram(this.quadProg);
            gl.uniform2f(this.quadLoc.res, this.width, this.height);
            gl.uniform4f(this.quadLoc.rect, x, y, w, h);
            gl.uniform1f(this.quadLoc.world, 0.0);
            gl.uniform4f(this.quadLoc.col, 1, 1, 1, alpha !== undefined ? alpha : 1);
            gl.uniform1f(this.quadLoc.useTex, 1.0);
            gl.activeTexture(gl.TEXTURE0);
            gl.bindTexture(gl.TEXTURE_2D, tex);
            gl.uniform1i(this.quadLoc.tex, 0);
            gl.bindVertexArray(this.emptyVao);
            gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
        }
    }

    return {
        tryCreate(canvas, forceMode) {
            try {
                const opts = {
                    alpha: true,
                    antialias: false,
                    depth: false,
                    stencil: false,
                    premultipliedAlpha: true,
                    powerPreference: "high-performance"
                };
                if (forceMode !== "webgl2") {
                    opts.failIfMajorPerformanceCaveat = true;
                }
                const gl = canvas.getContext("webgl2", opts);
                if (!gl) return null;
                let rendererName = String(gl.getParameter(gl.RENDERER) || "");
                const dbg = gl.getExtension("WEBGL_debug_renderer_info");
                if (dbg) {
                    rendererName = String(gl.getParameter(dbg.UNMASKED_RENDERER_WEBGL) || rendererName);
                }
                if (forceMode !== "webgl2" && /swiftshader|llvmpipe|software|basic render|warp|offscreen/i.test(rendererName)) {
                    try { console.info("[WebGL2] software renderer detected (" + rendererName + "), falling back to Canvas 2D"); } catch (e0) {}
                    return null;
                }
                const inst = new Renderer(canvas, gl);
                inst.rendererName = rendererName;
                return inst;
            } catch (e) {
                try { console.warn("[WebGL2] init failed, falling back to 2D:", e); } catch (e2) {}
                return null;
            }
        }
    };
})();
