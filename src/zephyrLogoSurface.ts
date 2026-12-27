const columns = 36;
const rows = 16;
const cameraDistance = 30;
const focalLength = 1 / Math.tan(Math.PI / 8); // 45° vertical field of view

// One indexed plane. Its vertex ID determines both the position and texture UV.
const vertexShader = `#version 300 es
out vec2 vUv;
uniform float uTime;
uniform vec2 uScale;
uniform vec2 uProjection;
uniform vec2 uRotation;

void main() {
  int row = gl_VertexID / ${columns + 1};
  int col = gl_VertexID % ${columns + 1};
  vUv = vec2(float(col) / ${columns}.0, 1.0 - float(row) / ${rows}.0);
  vec2 pos = vUv - 0.5;
  vec3 p = vec3(pos, 0.0);
  p.x += sin(uTime + pos.y * 1.4) * 0.018;
  p.y += cos(uTime * 0.75 + pos.x * 0.8) * 0.007;
  p.z += sin(uTime * 0.6 + pos.x) * 0.014;
  p.xy *= uScale;
  vec2 c = cos(uRotation);
  vec2 s = sin(uRotation);
  p.xz = mat2(c.y, -s.y, s.y, c.y) * p.xz;
  p.yz = mat2(c.x, s.x, -s.x, c.x) * p.yz;
  gl_Position = vec4(p.xy * uProjection, 0.0, ${cameraDistance}.0 - p.z);
}`;

const fragmentShader = `#version 300 es
precision highp float;
in vec2 vUv;
uniform float uTime;
uniform sampler2D uTexture;
out vec4 color;

void main() {
  float ripple = sin(uTime + vUv.y * 8.0) * 0.0003;
  color = texture(uTexture, vec2(vUv.x + ripple, vUv.y));
}`;

function planeIndices() {
  const indices = new Uint16Array(columns * rows * 6);
  let offset = 0;
  for (let y = 0; y < rows; y++) {
    for (let x = 0; x < columns; x++) {
      const a = y * (columns + 1) + x;
      const b = a + columns + 1;
      indices.set([a, b, a + 1, b, b + 1, a + 1], offset);
      offset += 6;
    }
  }
  return indices;
}

export function createLogoSurface() {
  const canvas = document.createElement("canvas");
  const gl = canvas.getContext("webgl2", { antialias: false, depth: false });
  if (!gl) return null;

  const program = gl.createProgram();
  const buffer = gl.createBuffer();
  const texture = gl.createTexture();
  const dispose = () => {
    gl.deleteBuffer(buffer);
    gl.deleteTexture(texture);
    gl.deleteProgram(program);
    gl.getExtension("WEBGL_lose_context")?.loseContext();
  };
  if (!program || !buffer || !texture) {
    dispose();
    return null;
  }

  for (const [type, source] of [[gl.VERTEX_SHADER, vertexShader], [gl.FRAGMENT_SHADER, fragmentShader]] as const) {
    const shader = gl.createShader(type);
    if (!shader) {
      dispose();
      return null;
    }
    gl.shaderSource(shader, source);
    gl.compileShader(shader);
    gl.attachShader(program, shader);
    gl.deleteShader(shader);
  }
  gl.linkProgram(program);
  if (!gl.getProgramParameter(program, gl.LINK_STATUS)) {
    console.warn("Logo shader link failed", gl.getProgramInfoLog(program));
    dispose();
    return null;
  }
  gl.useProgram(program);
  const time = gl.getUniformLocation(program, "uTime");
  const rotation = gl.getUniformLocation(program, "uRotation");
  const scale = gl.getUniformLocation(program, "uScale");
  const projection = gl.getUniformLocation(program, "uProjection");
  gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, buffer);
  gl.bufferData(gl.ELEMENT_ARRAY_BUFFER, planeIndices(), gl.STATIC_DRAW);
  gl.bindTexture(gl.TEXTURE_2D, texture);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
  gl.pixelStorei(gl.UNPACK_FLIP_Y_WEBGL, true);
  gl.enable(gl.BLEND);
  gl.blendFuncSeparate(gl.SRC_ALPHA, gl.ONE_MINUS_SRC_ALPHA, gl.ONE, gl.ONE_MINUS_SRC_ALPHA);

  return {
    canvas,
    dispose,
    resize(width: number, height: number, label: HTMLCanvasElement) {
      canvas.width = width;
      canvas.height = height;
      gl.viewport(0, 0, canvas.width, canvas.height);
      const aspect = width / height;
      const visibleHeight = 2 * cameraDistance / focalLength;
      const targetWidth = visibleHeight * Math.min(aspect * 0.86, 2.35);
      gl.uniform2f(scale, targetWidth, targetWidth * label.height / label.width);
      gl.uniform2f(projection, focalLength / aspect, focalLength);
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA, gl.RGBA, gl.UNSIGNED_BYTE, label);
    },
    draw(seconds: number, x: number, y: number) {
      gl.uniform1f(time, seconds);
      gl.uniform2f(rotation, x, y);
      gl.clear(gl.COLOR_BUFFER_BIT);
      gl.drawElements(gl.TRIANGLES, columns * rows * 6, gl.UNSIGNED_SHORT, 0);
    },
  };
}
