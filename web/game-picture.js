// Shows the game's pictures in the window as the app does, with the app's own shader: each pixel of
// the screen is made of the dots under it, so they stay sharp at any size. The canvas has a dot for
// each pixel of the screen, so the browser scales nothing.

export class GamePicture {
  // `shaders` are the app's. `placeOf(window, size)` says where the picture is: its left and bottom
  // edges, and its size. Without shaders there is no GPU, and the CPU draws it.
  constructor(canvas, shaders, placeOf) {
    this.canvas = canvas;
    this.shaders = shaders;
    this.placeOf = placeOf;
    this.last = null;
    this.gl = shaders && canvas.getContext("webgl2", { alpha: false, antialias: false, depth: false, stencil: false });
    if (this.gl) this.#start();
    else this.plain = canvas.getContext("2d", { alpha: false });
    canvas.addEventListener("webglcontextlost", (e) => e.preventDefault());
    canvas.addEventListener("webglcontextrestored", () => {
      this.#start();
      this.#upload();
      this.draw();
    });
    const sizes = new ResizeObserver(([entry]) => {
      // The exact number of the screen's pixels, where the browser says it: it knows how it rounds.
      const exact = entry.devicePixelContentBoxSize?.[0];
      const css = entry.contentBoxSize[0];
      const pixels = (css, exact) => {
        const about = css * devicePixelRatio;
        return exact && Math.abs(exact - about) <= 2 ? exact : Math.round(about);
      };
      const width = pixels(css.inlineSize, exact?.inlineSize);
      const height = pixels(css.blockSize, exact?.blockSize);
      if (!width || !height || (width === canvas.width && height === canvas.height)) return;
      [canvas.width, canvas.height] = [width, height];
      this.draw();
    });
    try {
      sizes.observe(canvas, { box: "device-pixel-content-box" });
    } catch {
      sizes.observe(canvas);
    }
  }

  #start() {
    const gl = this.gl;
    const program = gl.createProgram();
    for (const [i, source] of this.shaders.entries()) {
      const shader = gl.createShader(i === 0 ? gl.VERTEX_SHADER : gl.FRAGMENT_SHADER);
      gl.shaderSource(shader, source);
      gl.compileShader(shader);
      gl.attachShader(program, shader);
    }
    gl.linkProgram(program);
    if (!gl.getProgramParameter(program, gl.LINK_STATUS) && !gl.isContextLost()) {
      throw new Error(`the game's picture cannot be drawn: ${gl.getProgramInfoLog(program)}`);
    }
    gl.useProgram(program);
    this.size = gl.getUniformLocation(program, "size");
    this.place = gl.getUniformLocation(program, "place");
    gl.bindVertexArray(gl.createVertexArray());
    gl.bindTexture(gl.TEXTURE_2D, gl.createTexture());
    for (const filter of [gl.TEXTURE_MIN_FILTER, gl.TEXTURE_MAG_FILTER]) gl.texParameteri(gl.TEXTURE_2D, filter, gl.NEAREST);
    for (const wrap of [gl.TEXTURE_WRAP_S, gl.TEXTURE_WRAP_T]) gl.texParameteri(gl.TEXTURE_2D, wrap, gl.CLAMP_TO_EDGE);
    this.textured = "";
  }

  // The game's next picture: four bytes for each dot.
  show(rgba, width, height) {
    this.last?.frame?.close();
    this.last = { rgba, width, height };
    this.#upload();
    this.draw();
  }

  // A streamed game's next picture, as the browser's decoder gave it. It is kept until the next one.
  showFrame(frame) {
    this.last?.frame?.close();
    this.last = { frame, width: frame.displayWidth, height: frame.displayHeight };
    this.#upload();
    this.draw();
  }

  #upload() {
    const { gl, last } = this;
    if (!gl || !last) return;
    if (last.frame) {
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, gl.RGBA, gl.UNSIGNED_BYTE, last.frame);
      this.textured = "";
      return;
    }
    const { rgba, width, height } = last;
    const size = `${width}x${height}`;
    if (this.textured === size) {
      gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, width, height, gl.RGBA, gl.UNSIGNED_BYTE, rgba);
    } else {
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, width, height, 0, gl.RGBA, gl.UNSIGNED_BYTE, rgba);
      this.textured = size;
    }
  }

  // Draws the last picture where it is to be now.
  draw() {
    const { gl, canvas, last } = this;
    if (!last) return;
    const [x, y, w, h] = this.placeOf([canvas.width, canvas.height], [last.width, last.height]);
    this.at = { x, y: canvas.height - y - h, w, h };
    if (!gl) {
      this.#drawPlain();
      return;
    }
    gl.viewport(0, 0, canvas.width, canvas.height);
    gl.clearColor(0, 0, 0, 1);
    gl.clear(gl.COLOR_BUFFER_BIT);
    gl.viewport(x, y, w, h);
    gl.uniform2i(this.size, last.width, last.height);
    gl.uniform4f(this.place, x, y, w, h);
    gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
  }

  // On the CPU: the dots are made whole pixels first, a little more of them than there is room for, and
  // then fitted. So all are equally large, and only their edges are soft, as with the shader.
  #drawPlain() {
    const { plain, canvas, last, at } = this;
    const times = Math.max(1, Math.ceil(Math.max(at.w / last.width, at.h / last.height) - 0.001));
    const large = (this.large ??= document.createElement("canvas"));
    const [width, height] = [last.width * times, last.height * times];
    if (large.width !== width || large.height !== height) [large.width, large.height] = [width, height];
    const on = large.getContext("2d", { alpha: false });
    on.imageSmoothingEnabled = false;
    on.drawImage(this.alone(), 0, 0, width, height);
    plain.fillRect(0, 0, canvas.width, canvas.height);
    plain.imageSmoothingEnabled = width !== at.w || height !== at.h;
    plain.drawImage(large, at.x, at.y, at.w, at.h);
  }

  // Nothing is shown any more.
  clear() {
    this.last?.frame?.close();
    this.last = null;
    this.plain?.fillRect(0, 0, this.canvas.width, this.canvas.height);
    if (!this.gl) return;
    this.gl.clearColor(0, 0, 0, 1);
    this.gl.clear(this.gl.COLOR_BUFFER_BIT);
  }

  // The last picture alone, dot for dot, on a canvas of its own.
  alone() {
    const { rgba, frame, width, height } = this.last;
    const canvas = document.createElement("canvas");
    [canvas.width, canvas.height] = [width, height];
    if (frame) canvas.getContext("2d").drawImage(frame, 0, 0);
    else canvas.getContext("2d").putImageData(new ImageData(rgba, width, height), 0, 0);
    return canvas;
  }

  // Which dot is at this point of the page, or null outside of the picture.
  dotAt(clientX, clientY) {
    const { at, last, canvas } = this;
    if (!at || !last) return null;
    const box = canvas.getBoundingClientRect();
    const x = ((clientX - box.left) / box.width) * canvas.width - at.x;
    const y = ((clientY - box.top) / box.height) * canvas.height - at.y;
    const dot = [Math.floor((x / at.w) * last.width), Math.floor((y / at.h) * last.height)];
    return dot[0] >= 0 && dot[1] >= 0 && dot[0] < last.width && dot[1] < last.height ? dot : null;
  }
}
