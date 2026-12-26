// Offline full-range RGB compositor. Integer readback says nothing about panel HDR.
const vertex = `#version 300 es
void main() {
    vec2 p = vec2((gl_VertexID << 1) & 2, gl_VertexID & 2);
    gl_Position = vec4(p * 2.0 - 1.0, 0.0, 1.0);
}`;

const fragment = count => `#version 300 es
precision highp float;
precision highp int;
uniform highp usampler2DArray rasters;
uniform vec2 layer[${count}]; // maximum code, opacity
uniform float white, peak;
out highp uvec4 codes;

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
    for (int i = 0; i < ${count}; ++i) {
        vec4 src = vec4(texelFetch(rasters, ivec3(ivec2(gl_FragCoord.xy), i), 0)) / layer[i].x;
        float alpha = src.a * layer[i].y;
        if (alpha == 0.0) continue;
        vec3 nits = layer[i].x == 255.0 ? sdrNits(src.rgb) : pqNits(src.rgb);
        dst = mix(dst, nits, alpha);
    }
    vec3 p = pow(min(dst, peak) / 10000.0, vec3(m1));
    vec3 pq = pow((c1 + c2 * p) / (1.0 + c3 * p), vec3(m2));
    codes = uvec4(uvec3(roundEven(1023.0 * pq)), 1023u);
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
export function composePicturePlan(plan, layers) {
    const output = plan?.output;
    const formats = new Set(layers.map(layer => layer.format));
    if (plan?.version !== 1 || output?.owner !== 'compositor' || output.effect !== 'linear_mix' ||
        output.composition?.output !== 'hdr10' || output.composition.tone_map || output.requires ||
        formats.size !== 2 || !formats.has('sdr') || !formats.has('hdr10') ||
        !formats.has(plan.content?.dynamic_range)) {
        throw new RangeError('Expected a mixed SDR/PQ compositor plan');
    }
    return composePQ(layers, output.composition);
}

/** controller.picture_mix layer schema, back to front. Returns rows of BT.2020 PQ RGB10 triples. */
export function composePQ(layers, {sdr_white_nits: white, peak_nits: peak}) {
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
    const gl = new OffscreenCanvas(1, 1).getContext('webgl2');
    if (!gl) throw new Error('WebGL2 unavailable');
    try {
        const program = gl.createProgram();
        for (const [type, source] of [[gl.VERTEX_SHADER, vertex], [gl.FRAGMENT_SHADER, fragment(inputs.length)]]) {
            const shader = gl.createShader(type);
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

        // WebGL zero-initializes untouched texels (transparent). Row zero stays
        // row zero through upload, fragment coordinates and readPixels.
        const target = gl.TEXTURE_2D_ARRAY;
        gl.bindTexture(target, gl.createTexture());
        gl.texParameteri(target, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
        gl.texParameteri(target, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
        gl.texStorage3D(target, 1, gl.RGBA16UI, width, height, inputs.length);
        inputs.forEach(({x, y, w, h, data}, i) => {
            gl.texSubImage3D(target, 0, x, y, i, w, h, 1, gl.RGBA_INTEGER, gl.UNSIGNED_SHORT, data);
        });
        gl.bindFramebuffer(gl.FRAMEBUFFER, gl.createFramebuffer());
        const buffer = gl.createRenderbuffer();
        gl.bindRenderbuffer(gl.RENDERBUFFER, buffer);
        gl.renderbufferStorage(gl.RENDERBUFFER, gl.RGBA16UI, width, height);
        gl.framebufferRenderbuffer(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.RENDERBUFFER, buffer);
        if (gl.checkFramebufferStatus(gl.FRAMEBUFFER) !== gl.FRAMEBUFFER_COMPLETE) {
            throw new Error('Integer framebuffer unavailable');
        }
        gl.viewport(0, 0, width, height);
        gl.drawArrays(gl.TRIANGLES, 0, 3);
        const result = new Uint32Array(width * height * 4);
        gl.readPixels(0, 0, width, height, gl.RGBA_INTEGER, gl.UNSIGNED_INT, result);
        const error = gl.getError();
        if (error || gl.isContextLost()) throw new Error(`WebGL2 composition failed (${error})`);
        return Array.from({length: height}, (_, y) => Array.from({length: width}, (_, x) => {
            const i = 4 * (y * width + x);
            return [result[i], result[i + 1], result[i + 2]];
        }));
    } finally {
        gl.getExtension('WEBGL_lose_context')?.loseContext();
    }
}
