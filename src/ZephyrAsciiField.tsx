import type { JSX } from "preact";
import { useEffect, useMemo, useRef, useState } from "preact/hooks";
import { createLogoSurface } from "./zephyrLogoSurface";
import type { ShortcutTriggerMode } from "./domain";

type ZephyrAsciiFieldProps = {
  state: string;
  muted: boolean;
  shortcut: string;
  triggerMode: ShortcutTriggerMode;
};

type Glyph = {
  id: number;
  x: number;
  y: number;
  size: number;
  opacity: number;
  drift: number;
};

type Point = {
  x: number;
  y: number;
};

const glyphTokens = [
  "言",
  "语",
  "声",
  "字",
  "词",
  "句",
  "文",
  "译",
  "意",
  "音",
  "云",
  "流",
  "录",
  "写",
  "听",
  "读",
  "思",
  "问",
  "答",
  "述",
  "记",
  "篇",
  "章",
  "段",
  "行",
  "点",
  "墨",
  "白",
  "风",
  "息",
  "轻",
  "响",
  "明",
  "暗",
  "浮",
  "落",
  "连",
  "续",
  "变",
  "化",
  "识",
  "别",
  "输",
  "入",
];

export function ZephyrAsciiField({ state, muted, shortcut, triggerMode }: ZephyrAsciiFieldProps) {
  const fieldRef = useRef<HTMLDivElement>(null);
  const logoRef = useRef<HTMLDivElement>(null);
  const rafRef = useRef<number | undefined>(undefined);
  const pendingMouse = useRef<Point | null>(null);
  const [mouse, setMouse] = useState<Point>({ x: -100, y: -100 });
  const [glyphVersion, setGlyphVersion] = useState(0);

  const glyphs = useMemo(() => buildGlyphs(), []);
  const glyphStyles = useMemo(() => glyphs.map((glyph) => glyphStyle(glyph, mouse)), [glyphs, mouse]);
  const tone = state.toLowerCase();

  useEffect(() => {
    let timer: number | undefined;
    const syncVisibility = () => {
      if (document.visibilityState !== "visible") {
        window.clearInterval(timer);
        timer = undefined;
      } else if (timer === undefined) {
        timer = window.setInterval(() => setGlyphVersion((version) => version + 1), 720);
      }
    };
    syncVisibility();
    document.addEventListener("visibilitychange", syncVisibility);
    return () => {
      document.removeEventListener("visibilitychange", syncVisibility);
      window.clearInterval(timer);
    };
  }, []);

  useEffect(() => {
    const container = logoRef.current;
    if (!container) return;

    const renderer = new ZephyrAsciiRenderer(container);
    renderer.start();
    return () => renderer.dispose();
  }, []);

  function handlePointerMove(event: JSX.TargetedPointerEvent<HTMLDivElement>) {
    const rect = fieldRef.current?.getBoundingClientRect();
    if (!rect) return;
    pendingMouse.current = {
      x: ((event.clientX - rect.left) / rect.width) * 100,
      y: ((event.clientY - rect.top) / rect.height) * 100,
    };
    if (rafRef.current !== undefined) return;
    rafRef.current = window.requestAnimationFrame(() => {
      rafRef.current = undefined;
      if (pendingMouse.current) setMouse(pendingMouse.current);
    });
  }

  useEffect(() => {
    return () => {
      if (rafRef.current !== undefined) window.cancelAnimationFrame(rafRef.current);
    };
  }, []);

  return (
    <div
      ref={fieldRef}
      className={`zephyr-field ${muted ? "muted" : ""} tone-${tone}`}
      onPointerMove={handlePointerMove}
    >
      <div className="glyph-field" aria-hidden="true">
        {glyphs.map((glyph) => (
          <span key={glyph.id} className="glyph" style={glyphStyles[glyph.id]}>
            {glyphText(glyph, glyphVersion)}
          </span>
        ))}
      </div>
      <div ref={logoRef} className="zephyr-ascii-logo" aria-label="Zephyr" />
      <div className="zephyr-caption" aria-hidden="true">
        <span>Zephyr</span>
        <span>
          {triggerMode === "toggle"
            ? "按一下 " + shortcut + " 开始，再按一下结束"
            : "按住 " + shortcut + " 说话，松开结束"}
        </span>
      </div>
    </div>
  );
}

function buildGlyphs(): Glyph[] {
  const columns = 30;
  const rows = 22;
  const glyphs: Glyph[] = [];

  for (let col = 0; col < columns; col += 1) {
    for (let row = 0; row < rows; row += 1) {
      const id = col * rows + row;
      glyphs.push({
        id,
        x: 2 + (col / (columns - 1)) * 96 + (((row + col) % 3) - 1) * 0.22,
        y: 1 + (row / (rows - 1)) * 98,
        size: 12 + ((col + row) % 4),
        opacity: 0.08 + (((id * 7) % 10) / 100),
        drift: 18 + ((id * 5) % 18),
      });
    }
  }

  return glyphs;
}

function glyphStyle(glyph: Glyph, mouse: Point) {
  const dx = glyph.x - mouse.x;
  const dy = glyph.y - mouse.y;
  const distance = Math.sqrt(dx * dx + dy * dy);
  const influence = Math.max(0, 1 - distance / 18);
  const pushX = dx * influence * 0.22;
  const pushY = dy * influence * 0.22;
  const glow = influence * 0.2;
  const ink = Math.round(38 - influence * 22);

  return {
    left: `${glyph.x}%`,
    top: `${glyph.y}%`,
    fontSize: `${glyph.size}px`,
    opacity: glyph.opacity + glow,
    "--drift": `${glyph.drift}s`,
    color: `rgba(${ink}, ${ink + 10}, ${ink + 18}, ${0.64 + influence * 0.28})`,
    transform: `translate(${pushX}px, ${pushY}px) rotate(${(pushX - pushY) * 0.22}deg)`,
  } as JSX.CSSProperties;
}

function glyphText(glyph: Glyph, version: number) {
  const phase = Math.floor(version / (1 + (glyph.id % 5)));
  return glyphTokens[(glyph.id * 11 + phase * 7 + (glyph.id % 13)) % glyphTokens.length];
}

class ZephyrAsciiRenderer {
  private container: HTMLDivElement;
  private surface = createLogoSurface();
  private rotation = { x: 0, y: 0 };
  private textCanvas = document.createElement("canvas");
  private sampleCanvas = document.createElement("canvas");
  private sampleContext = this.sampleCanvas.getContext("2d", { willReadFrequently: true });
  private pre = document.createElement("pre");
  private resizeObserver: ResizeObserver | null = null;
  private animationFrame = 0;
  private lastAsciiAt = 0;
  private mouse = { x: 0.5, y: 0.5 };
  private running = false;

  constructor(container: HTMLDivElement) {
    this.container = container;
    this.handlePointerMove = this.handlePointerMove.bind(this);
    this.handleVisibilityChange = this.handleVisibilityChange.bind(this);
  }

  start() {
    this.pre.className = "ascii-logo-pre";
    this.container.appendChild(this.pre);

    this.surface?.canvas.addEventListener("webglcontextlost", this.handleContextLoss);
    this.resize();

    this.resizeObserver = new ResizeObserver(() => this.resize());
    this.resizeObserver.observe(this.container);
    this.container.addEventListener("pointermove", this.handlePointerMove);
    document.addEventListener("visibilitychange", this.handleVisibilityChange);
    this.running = true;
    this.animate();
  }

  dispose() {
    this.running = false;
    if (this.animationFrame) cancelAnimationFrame(this.animationFrame);
    this.resizeObserver?.disconnect();
    this.container.removeEventListener("pointermove", this.handlePointerMove);
    document.removeEventListener("visibilitychange", this.handleVisibilityChange);
    this.surface?.canvas.removeEventListener("webglcontextlost", this.handleContextLoss);
    this.surface?.dispose();
    this.pre.remove();
  }

  private handleContextLoss = () => {
    // Keep a static ASCII label if the GPU becomes unavailable.
    this.surface = null;
    if (this.animationFrame) cancelAnimationFrame(this.animationFrame);
    this.animationFrame = 0;
    this.resize();
  };

  private resize() {
    const rect = this.container.getBoundingClientRect();
    const width = Math.max(1, rect.width);
    const height = Math.max(1, rect.height);
    this.drawTextTexture(width);
    this.resetAsciiCanvas(width, height);
    if (this.surface) {
      this.surface.resize(width, height, this.textCanvas);
    } else {
      this.asciify(width / height);
    }
  }

  private drawTextTexture(width: number) {
    const context = this.textCanvas.getContext("2d");
    if (!context) return;

    const fontSize = Math.round(Math.min(240, Math.max(96, width * 0.18)));
    const font = `600 ${fontSize}px Georgia, Cambria, "Times New Roman", serif`;
    context.font = font;
    const metrics = context.measureText("Zephyr");
    const canvasWidth = Math.ceil(metrics.width + 48);
    const canvasHeight = Math.ceil(fontSize * 1.2);
    this.textCanvas.width = canvasWidth;
    this.textCanvas.height = canvasHeight;
    context.clearRect(0, 0, canvasWidth, canvasHeight);
    context.fillStyle = "rgba(35, 43, 49, 0.88)";
    context.font = font;
    context.textBaseline = "middle";
    context.fillText("Zephyr", 24, canvasHeight / 2);
  }

  private resetAsciiCanvas(width: number, height: number) {
    const fontSize = width < 640 ? 9 : 10;
    const cols = Math.max(48, Math.floor(width / (fontSize * 0.62)));
    const rows = Math.max(28, Math.floor(height / fontSize));
    this.sampleCanvas.width = cols;
    this.sampleCanvas.height = rows;
    this.pre.style.fontSize = `${fontSize}px`;
    this.pre.style.lineHeight = `${fontSize}px`;
  }

  private animate = () => {
    if (!this.running || !this.surface) return;
    if (document.visibilityState !== "visible") {
      this.animationFrame = 0;
      return;
    }

    const time = performance.now() * 0.001;
    this.rotation.x += ((0.5 - this.mouse.y) * 0.026 - this.rotation.x) * 0.014;
    this.rotation.y += ((this.mouse.x - 0.5) * 0.038 - this.rotation.y) * 0.014;

    if (time - this.lastAsciiAt > 0.034) {
      this.lastAsciiAt = time;
      // Only the sampled ASCII text is visible. Keep pointer smoothing at
      // display cadence, but draw the offscreen canvas only when it is read.
      this.surface.draw(time * 0.35, this.rotation.x, this.rotation.y);
      this.asciify();
    }
    this.animationFrame = requestAnimationFrame(this.animate);
  };

  private asciify(aspect = 1) {
    if (!this.sampleContext) return;
    const width = this.sampleCanvas.width;
    const height = this.sampleCanvas.height;
    this.sampleContext.clearRect(0, 0, width, height);
    if (this.surface) {
      this.sampleContext.drawImage(this.surface.canvas, 0, 0, width, height);
    } else {
      const w = width * Math.min(0.86, 2.35 / aspect);
      const h = (w / width) * height * aspect * (this.textCanvas.height / this.textCanvas.width);
      this.sampleContext.drawImage(this.textCanvas, (width - w) / 2, (height - h) / 2, w, h);
    }
    const data = this.sampleContext.getImageData(0, 0, width, height).data;
    const charset = " .'`^,:;Il!i~+_-?][}{1)(|/tfjrxnuvczXYUJCLQ0OZmwqpdbkhao*#MW&8%B@$";
    let output = "";

    for (let y = 0; y < height; y += 1) {
      for (let x = 0; x < width; x += 1) {
        const index = (x + y * width) * 4;
        const alpha = data[index + 3];
        if (alpha < 10) {
          output += " ";
          continue;
        }
        const gray = (0.3 * data[index] + 0.6 * data[index + 1] + 0.1 * data[index + 2]) / 255;
        const charIndex = Math.max(0, Math.min(charset.length - 1, Math.floor((1 - gray) * (charset.length - 1))));
        output += charset[charIndex];
      }
      output += "\n";
    }

    this.pre.textContent = output;
  }

  private handlePointerMove(event: PointerEvent) {
    const rect = this.container.getBoundingClientRect();
    this.mouse = {
      x: (event.clientX - rect.left) / rect.width,
      y: (event.clientY - rect.top) / rect.height,
    };
  }

  private handleVisibilityChange() {
    if (document.visibilityState !== "visible" && this.animationFrame) {
      cancelAnimationFrame(this.animationFrame);
      this.animationFrame = 0;
      return;
    }
    if (document.visibilityState === "visible" && this.running && !this.animationFrame) {
      this.animate();
    }
  }
}
