// Draws the app's interface on the page's GPU, with the app's own shader. The wasm says what to draw as
// a list (`UiBatches::for_page` in forge-app has its form), so that the browser's CPU paints nothing.

// What a page's GPU is, or null where there is none. Browsers also give a WebGL that the CPU runs
// (llvmpipe, SwiftShader), which costs more than the app's own drawing: `isSoftware` knows their names.
export function realGpu(isSoftware) {
  const probe = document.createElement("canvas").getContext("webgl2", { failIfMajorPerformanceCaveat: true });
  if (!probe) return null;
  const named = probe.getExtension("WEBGL_debug_renderer_info");
  const name = String(probe.getParameter(named ? named.UNMASKED_RENDERER_WEBGL : probe.RENDERER));
  probe.getExtension("WEBGL_lose_context")?.loseContext();
  return isSoftware(name) ? null : name;
}

// An instance is five parts of four floats each.
const PARTS = 5;
const INSTANCE = PARTS * 4 * 4;
// How long a GPU that went away has to come back.
const PATIENCE = 4000;

export class InterfacePicture {
  // `onBack` is called when there is a new GPU after one was lost: it has none of the textures.
  // `onGone` is called when none came.
  constructor(canvas, shaders, { onBack, onGone }) {
    this.canvas = canvas;
    this.shaders = shaders;
    this.gl = canvas.getContext("webgl2", { alpha: true, antialias: false, depth: false, stencil: false });
    if (!this.gl) throw new Error("there is no WebGL");
    this.#start();
    let gone;
    canvas.addEventListener("webglcontextlost", (e) => {
      e.preventDefault();
      clearTimeout(gone);
      gone = setTimeout(onGone, PATIENCE);
    });
    canvas.addEventListener("webglcontextrestored", () => {
      clearTimeout(gone);
      this.#start();
      onBack();
    });
  }

  get lost() {
    return this.gl.isContextLost();
  }

  #start() {
    const gl = this.gl;
    this.textures = new Map();
    const program = gl.createProgram();
    for (const [i, source] of this.shaders.entries()) {
      const shader = gl.createShader(i === 0 ? gl.VERTEX_SHADER : gl.FRAGMENT_SHADER);
      gl.shaderSource(shader, source);
      gl.compileShader(shader);
      gl.attachShader(program, shader);
    }
    gl.linkProgram(program);
    if (!gl.getProgramParameter(program, gl.LINK_STATUS) && !gl.isContextLost()) {
      throw new Error(`the interface cannot be drawn: ${gl.getProgramInfoLog(program)}`);
    }
    gl.useProgram(program);
    this.viewport = gl.getUniformLocation(program, "u_viewport");
    gl.uniform1i(gl.getUniformLocation(program, "u_tex"), 0);
    gl.bindVertexArray(gl.createVertexArray());
    gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());
    for (let part = 0; part < PARTS; part++) {
      gl.enableVertexAttribArray(part);
      gl.vertexAttribDivisor(part, 1);
    }
    // The canvas is seen over the page, and over a game, so its own opacity has to be right too.
    gl.enable(gl.BLEND);
    gl.blendFuncSeparate(gl.SRC_ALPHA, gl.ONE_MINUS_SRC_ALPHA, gl.ONE, gl.ONE_MINUS_SRC_ALPHA);
  }

  // Draws the list that is at `at` in the wasm's memory.
  draw(memory, at) {
    const { gl, canvas, textures } = this;
    const words = new Int32Array(memory, at);
    const [instances, count, red, green, blue, opacity, calls, uploads, releases] = words;
    const firstUpload = 9 + calls * 7;
    const firstRelease = firstUpload + uploads * 8;

    for (let i = 0; i < releases; i++) {
      const id = words[firstRelease + i];
      gl.deleteTexture(textures.get(id) ?? null);
      textures.delete(id);
    }
    for (let i = 0; i < uploads; i++) {
      const [id, whole, x, y, w, h, bytes, pixels] = words.subarray(firstUpload + i * 8);
      if (w && h) this.#upload(id, whole, [x, y, w, h], new Uint8Array(memory, pixels >>> 0, w * h * bytes), bytes);
    }

    gl.viewport(0, 0, canvas.width, canvas.height);
    gl.disable(gl.SCISSOR_TEST);
    const a = opacity / 255;
    gl.clearColor((red / 255) * a, (green / 255) * a, (blue / 255) * a, a);
    gl.clear(gl.COLOR_BUFFER_BIT);
    if (!count) return;
    gl.uniform2f(this.viewport, canvas.width, canvas.height);
    gl.bufferData(gl.ARRAY_BUFFER, new Uint8Array(memory, instances >>> 0, count * INSTANCE), gl.STREAM_DRAW);
    for (let i = 0; i < calls; i++) {
      const [start, many, texture, x, y, w, h] = words.subarray(9 + i * 7);
      if (w < 0) {
        gl.disable(gl.SCISSOR_TEST);
      } else {
        gl.enable(gl.SCISSOR_TEST);
        gl.scissor(x, canvas.height - y - h, w, h);
      }
      if (texture >= 0) {
        if (!textures.has(texture)) continue;
        gl.bindTexture(gl.TEXTURE_2D, textures.get(texture));
      }
      for (let part = 0; part < PARTS; part++) {
        gl.vertexAttribPointer(part, 4, gl.FLOAT, false, INSTANCE, start * INSTANCE + part * 16);
      }
      gl.drawArraysInstanced(gl.TRIANGLE_STRIP, 0, 4, many);
    }
  }

  #upload(id, whole, [x, y, w, h], pixels, bytes) {
    const { gl, textures } = this;
    const colour = bytes === 4;
    const format = colour ? gl.RGBA : gl.RED;
    if (!whole && !textures.has(id)) return;
    if (!textures.has(id)) textures.set(id, gl.createTexture());
    gl.bindTexture(gl.TEXTURE_2D, textures.get(id));
    gl.pixelStorei(gl.UNPACK_ALIGNMENT, bytes);
    if (!whole) {
      gl.texSubImage2D(gl.TEXTURE_2D, 0, x, y, w, h, format, gl.UNSIGNED_BYTE, pixels);
      return;
    }
    gl.texImage2D(gl.TEXTURE_2D, 0, colour ? gl.RGBA8 : gl.R8, w, h, 0, format, gl.UNSIGNED_BYTE, pixels);
    for (const wrap of [gl.TEXTURE_WRAP_S, gl.TEXTURE_WRAP_T]) gl.texParameteri(gl.TEXTURE_2D, wrap, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
    // Pictures are often shown smaller than they are.
    const smaller = colour && w >= 4 && h >= 4;
    if (smaller) gl.generateMipmap(gl.TEXTURE_2D);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, smaller ? gl.LINEAR_MIPMAP_LINEAR : gl.LINEAR);
  }
}
