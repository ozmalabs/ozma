// Offline full-range RGB compositor. Integer readback says nothing about panel HDR.
const vertex = `#version 300 es
void main() {
    vec2 p = vec2((gl_VertexID << 1) & 2, gl_VertexID & 2);
    gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
}`;

const fragment = (count, preview = false) => `#version 300 es
precision highp float;
precision highp int;
uniform highp usampler2DArray rasters;
uniform vec2 layer[${count}]; // maximum code, opacity
uniform float white, peak;
out highp ${preview ? 'vec4' : 'uvec4'} codes;

const float m1 = 2610.0 / 16384.0, m2 = 2523.0 / 32.0;
const float c1 = 3424.0 / 4096.0, c2 = 2413.0 / 128.0, c3 = 2392.0 / 128.0;
vec3 pqNits(vec3 v) {
    vec3 p = pow(v, vec3(1.0 / m2));
    return 10000.0 * pow(max(p - c1, 0.0) / (c2 - c3 * p), vec3(1.0 / m1));
}
vec3 sdrNits(vec3 v) {
    vec3 rgb = mix(pow((v + 0.055) / 1.055, vec3(2.4)), v / 12.92,
                   lessThanEqual(v, vec3(0.04045)));
    // GLSL matrix constructors take columns.
    return mat3(0.627403896, 0.069097289, 0.016391439,
                0.329283038, 0.919540395, 0.088013308,
                0.043313066, 0.011362316, 0.895595253) * (white * rgb);
}
void main() {
    vec3 dst = vec3(0.0);
    bool hdrVisible = false;
    for (int i = 0; i < ${count}; ++i) {
        ivec2 xy = ivec2(gl_FragCoord.xy);
        ${preview ? 'xy.y = textureSize(rasters, 0).y - 1 - xy.y;' : ''}
        vec4 src = vec4(texelFetch(rasters, ivec3(xy, i), 0)) / layer[i].x;
        float alpha = src.a * layer[i].y;
        if (alpha == 0.0) continue;
        if (layer[i].x == 1023.0 || alpha == 1.0) hdrVisible = layer[i].x == 1023.0;
        vec3 nits = layer[i].x == 255.0 ? sdrNits(src.rgb) : pqNits(src.rgb);
        dst = mix(dst, nits, alpha);
    }
    ${preview ? `
    vec3 rgb = mat3(1.660491002, -0.124550475, -0.018150763,
                    -0.587641139, 1.132899897, -0.100578898,
                    -0.072849863, -0.008349422, 1.118729661) * dst / white;
    float brightest = max(rgb.r, max(rgb.g, rgb.b));
    if (hdrVisible && brightest > 0.5) rgb *= (1.0 - 0.25 / brightest) / brightest;
    rgb = clamp(rgb, 0.0, 1.0);
    codes = vec4(mix(1.055 * pow(rgb, vec3(1.0 / 2.4)) - 0.055, 12.92 * rgb,
                     lessThanEqual(rgb, vec3(0.0031308))), 1.0);` : `
    vec3 p = pow(min(dst, peak) / 10000.0, vec3(m1));
    vec3 pq = pow((c1 + c2 * p) / (1.0 + c3 * p), vec3(m2));
    codes = uvec4(uvec3(roundEven(1023.0 * pq)), 1023u);`}
}`;

function prepare({format, pixels, x = 0, y = 0, opacity = 1, ...extra}, width, height) {
    const limit = format === 'sdr' ? 255 : format === 'hdr10' ? 1023 : 0;
    const w = pixels?.[0]?.length, h = pixels?.length;
    if (!limit || Object.keys(extra).length || !Array.isArray(pixels) || !w ||
        !Number.isInteger(x) || !Number.isInteger(y) || x < 0 || y < 0 ||
        x + w > width || y + h > height || !Number.isFinite(opacity) || opacity < 0 || opacity > 1) {
        throw new RangeError('Invalid layer or bounds');
    }
    const data = new Uint16Array(w * h * 4);
    let offset = 0;
    for (const row of pixels) {
        if (!Array.isArray(row) || row.length !== w) throw new RangeError('Expected rectangular raster');
        for (const pixel of row) {
            if (!Array.isArray(pixel) || ![3, 4].includes(pixel.length)) throw new TypeError('Expected RGB(A)');
            for (const code of pixel) {
                if (!Number.isInteger(code) || code < 0 || code > limit) throw new RangeError('Invalid code');
                data[offset++] = code;
            }
            if (pixel.length === 3) data[offset++] = limit;
        }
    }
    return {w, h, x, y, data, limit, opacity};
}

/** Execute only the mixed PQ branch of a trusted v1 controller plan. */
export function createPicturePipeline(plan, layers, previewCanvas = null) {
    const output = plan?.output;
    const formats = new Set(layers.map(layer => layer.format));
    if (plan?.version !== 1 || output?.owner !== 'compositor' || output.effect !== 'linear_mix' ||
        output.composition?.output !== 'hdr10' || output.composition.tone_map || output.requires ||
        formats.size !== 2 || !formats.has('sdr') || !formats.has('hdr10') ||
        !formats.has(plan.content?.dynamic_range)) {
        throw new RangeError('Expected a mixed SDR/PQ compositor plan');
    }
    return createPQPipeline(layers, output.composition, previewCanvas);
}

function snapshot(pipeline) {
    try {
        pipeline.render();
        return pipeline.readCodes();
    } finally {
        pipeline.dispose();
    }
}

export function composePicturePlan(plan, layers) {
    return snapshot(createPicturePipeline(plan, layers));
}

export function composePQ(layers, options) {
    return snapshot(createPQPipeline(layers, options));
}

/** One pending update per layer. Submitted buffers must stay immutable until presentation. */
export function schedulePictureFrames(pipeline, present, clock = globalThis) {
    const pending = new Map();
    let frame = null, stopped = false, replaced = 0;
    function flush(timestamp) {
        frame = null;
        if (stopped) return;
        try {
            for (const [index, data] of pending) pipeline.update(index, data);
            pending.clear();
            present(pipeline.render(), timestamp);
        } catch (error) {
            stop();
            throw error;
        }
    }
    function submit(index, data) {
        if (stopped) throw new Error('Frame scheduler stopped');
        if (!Number.isInteger(index) || index < 0 || index >= pipeline.layerCount ||
            !(data instanceof Uint16Array)) throw new RangeError('Invalid frame submission');
        if (pending.has(index)) replaced++;
        pending.set(index, data);
        if (frame === null) frame = clock.requestAnimationFrame(flush);
    }
    function stop() {
        if (stopped) return;
        stopped = true;
        if (frame !== null) clock.cancelAnimationFrame(frame);
        pending.clear();
        pipeline.dispose();
    }
    return {submit, stop, stats: () => ({...pipeline.stats(), replaced, pending: pending.size})};
}

/** Fixed geometry, back to front. Subsequent updates take packed straight RGBA16. */
export function createPQPipeline(layers, {sdr_white_nits: white, peak_nits: peak}, previewCanvas = null) {
    if (![white, peak].every(Number.isFinite) || !(0 < white && white <= peak && peak <= 10000)) {
        throw new RangeError('Require 0 < sdr_white_nits <= peak_nits <= 10000');
    }
    if (!Array.isArray(layers) || !layers.length) throw new TypeError('Expected layers');
    const width = layers[0].pixels?.[0]?.length, height = layers[0].pixels?.length;
    if (!Number.isSafeInteger(width) || !Number.isSafeInteger(height) || !width || !height ||
        width > 8192 || height > 8192 || layers.length > 16 || width * height * layers.length > 16777216) {
        throw new RangeError('Raster exceeds offline composition limits');
    }
    const inputs = layers.map(layer => prepare(layer, width, height));
    const canvas = previewCanvas ?? new OffscreenCanvas(1, 1);
    if (previewCanvas) {
        canvas.width = width;
        canvas.height = height;
    }
    const gl = canvas.getContext('webgl2', {antialias: false, alpha: false});
    if (!gl) throw new Error('WebGL2 unavailable');
    let disposed = false, dirty = true;
    let draws = 0, uploads = 0, readbacks = 0;
    const cleanups = [];
    function own(resource, remove) {
        if (!resource) throw new Error('WebGL2 allocation failed');
        cleanups.push(() => remove.call(gl, resource));
        return resource;
    }
    function dispose() {
        if (disposed) return;
        disposed = true;
        for (const cleanup of cleanups.reverse()) cleanup();
        gl.getExtension('WEBGL_lose_context')?.loseContext();
    }
    function check() {
        if (disposed || gl.isContextLost()) throw new Error('Inactive PQ pipeline');
        const error = gl.getError();
        if (error) throw new Error(`WebGL2 composition failed (${error})`);
    }
    function compile(preview) {
        const program = own(gl.createProgram(), gl.deleteProgram);
        for (const [type, source] of [[gl.VERTEX_SHADER, vertex], [gl.FRAGMENT_SHADER, fragment(inputs.length, preview)]]) {
            const shader = own(gl.createShader(type), gl.deleteShader);
            gl.shaderSource(shader, source);
            gl.compileShader(shader);
            if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) throw new Error(gl.getShaderInfoLog(shader));
            gl.attachShader(program, shader);
        }
        gl.linkProgram(program);
        if (!gl.getProgramParameter(program, gl.LINK_STATUS)) throw new Error(gl.getProgramInfoLog(program));
        gl.useProgram(program);
        gl.uniform1f(gl.getUniformLocation(program, 'white'), white);
        gl.uniform1f(gl.getUniformLocation(program, 'peak'), peak);
        gl.uniform2fv(gl.getUniformLocation(program, 'layer[0]'), inputs.flatMap(l => [l.limit, l.opacity]));
        return program;
    }
    try {
        const program = compile(false);
        const preview = previewCanvas ? compile(true) : null;

        // WebGL zero-initializes untouched texels (transparent). Row zero stays
        // row zero through upload, fragment coordinates and readPixels.
        const target = gl.TEXTURE_2D_ARRAY;
        const rasters = own(gl.createTexture(), gl.deleteTexture);
        gl.bindTexture(target, rasters);
        gl.texParameteri(target, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
        gl.texParameteri(target, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
        gl.texStorage3D(target, 1, gl.RGBA16UI, width, height, inputs.length);
        function upload(i, data) {
            const {x, y, w, h} = inputs[i];
            gl.activeTexture(gl.TEXTURE0);
            gl.bindTexture(target, rasters);
            gl.texSubImage3D(target, 0, x, y, i, w, h, 1, gl.RGBA_INTEGER, gl.UNSIGNED_SHORT, data);
            dirty = true;
            uploads++;
        }
        inputs.forEach((input, i) => {
            upload(i, input.data);
            input.data = null;
        });
        const framebuffer = own(gl.createFramebuffer(), gl.deleteFramebuffer);
        const texture = own(gl.createTexture(), gl.deleteTexture);
        gl.bindFramebuffer(gl.FRAMEBUFFER, framebuffer);
        gl.bindTexture(gl.TEXTURE_2D, texture);
        gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
        gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
        gl.texStorage2D(gl.TEXTURE_2D, 1, gl.RGBA16UI, width, height);
        gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, texture, 0);
        if (gl.checkFramebufferStatus(gl.FRAMEBUFFER) !== gl.FRAMEBUFFER_COMPLETE) {
            throw new Error('Integer framebuffer unavailable');
        }
        check();
        const output = Object.freeze({gl, texture, width, height});
        function update(index, data) {
            check();
            const input = Number.isInteger(index) && inputs[index];
            if (!input || !(data instanceof Uint16Array) || data.length !== 4 * input.w * input.h) {
                throw new RangeError('Expected a matching packed RGBA layer');
            }
            for (let i = 0; i < data.length; i++) {
                if (data[i] > input.limit) throw new RangeError('Invalid layer code');
            }
            upload(index, data);
            check();
        }
        function render() {
            check();
            if (dirty) {
                gl.bindFramebuffer(gl.FRAMEBUFFER, framebuffer);
                gl.useProgram(program);
                gl.activeTexture(gl.TEXTURE0);
                gl.bindTexture(target, rasters);
                gl.viewport(0, 0, width, height);
                gl.drawArrays(gl.TRIANGLES, 0, 3);
                if (preview) {
                    gl.bindFramebuffer(gl.FRAMEBUFFER, null);
                    gl.useProgram(preview);
                    gl.drawArrays(gl.TRIANGLES, 0, 3);
                }
                check();
                draws++;
                dirty = false;
            }
            return output;
        }
        function readCodes() {
            render();
            gl.bindFramebuffer(gl.READ_FRAMEBUFFER, framebuffer);
            const result = new Uint32Array(width * height * 4);
            gl.readPixels(0, 0, width, height, gl.RGBA_INTEGER, gl.UNSIGNED_INT, result);
            check();
            readbacks++;
            return Array.from({length: height}, (_, y) => Array.from({length: width}, (_, x) => {
                const i = 4 * (y * width + x);
                return [result[i], result[i + 1], result[i + 2]];
            }));
        }
        return {layerCount: inputs.length, update, render, readCodes, dispose,
                stats: () => ({draws, uploads, readbacks})};
    } catch (error) {
        dispose();
        throw error;
    }
}
