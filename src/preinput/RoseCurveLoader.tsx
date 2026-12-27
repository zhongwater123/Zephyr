import { useLayoutEffect, useRef } from "preact/hooks";

const PARTICLE_COUNT = 54;
const ACTIVE_GLOW_PARTICLE_COUNT = 8;
const ROSE_PATH = buildRosePath(1);
const PARTICLES = Array.from({ length: PARTICLE_COUNT }, (_, index) => {
  const offset = index / (PARTICLE_COUNT - 1);
  const fade = Math.pow(1 - offset, 0.9);
  return {
    phase: offset * 0.27,
    radius: (0.5 + fade * 1.9).toFixed(2),
    opacity: (0.01 + fade * 0.82).toFixed(3),
  };
});

export function RoseCurveLoader({
  compact = false,
  label = "正在聆听",
}: {
  compact?: boolean;
  label?: string;
}) {
  const groupRef = useRef<SVGGElement | null>(null);
  const pathRef = useRef<SVGPathElement | null>(null);
  const particleRefs = useRef<Array<SVGCircleElement | null>>([]);

  useLayoutEffect(() => {
    const reducedMotion = window.matchMedia?.("(prefers-reduced-motion: reduce)").matches ?? false;
    if (reducedMotion) {
      renderRoseFrame(groupRef.current, pathRef.current, particleRefs.current, 0, 1);
      return;
    }

    let frameId = 0;
    const startedAt = performance.now();

    const renderFrame = (now: number) => {
      const elapsed = now - startedAt;
      const progress = (elapsed % 3600) / 3600;
      renderRoseFrame(
        groupRef.current,
        pathRef.current,
        particleRefs.current,
        -((elapsed % 22000) / 22000) * 360,
        progress,
        getRoseDetailScale(elapsed),
      );
      frameId = requestAnimationFrame(renderFrame);
    };

    frameId = requestAnimationFrame(renderFrame);
    return () => cancelAnimationFrame(frameId);
  }, []);

  return (
    <span
      className={"preinput-loader" + (compact ? " preinput-loader--compact" : "")}
      aria-label={label}
    >
      <svg className="preinput-loader__curve" viewBox="0 0 100 100" aria-hidden="true">
        <g ref={groupRef}>
          <path ref={pathRef} d={ROSE_PATH} className="preinput-loader__track" />
          {PARTICLES.map(({ radius, opacity }, index) => (
            <circle
              key={index}
              r={radius}
              opacity={opacity}
              ref={(node) => {
                particleRefs.current[index] = node;
              }}
              className={`preinput-loader__particle${
                index < ACTIVE_GLOW_PARTICLE_COUNT ? " preinput-loader__particle--active" : ""
              }`}
            />
          ))}
        </g>
      </svg>
      {compact ? null : <span className="preinput-loader__label">{label}</span>}
    </span>
  );
}

function renderRoseFrame(
  group: SVGGElement | null,
  path: SVGPathElement | null,
  particles: Array<SVGCircleElement | null>,
  rotation: number,
  progress: number,
  detailScale = 1,
) {
  group?.setAttribute("transform", `rotate(${rotation.toFixed(2)} 50 50)`);
  // The pulse scales the whole path about its center. The track already
  // uses a non-scaling stroke, so the path data can stay fixed.
  const scale = roseRadius(detailScale) / roseRadius(1);
  path?.setAttribute("transform", `translate(50 50) scale(${scale}) translate(-50 -50)`);
  particles.forEach((node, index) => {
    if (!node) return;
    const particle = getRosePoint(normalizeRoseProgress(progress - PARTICLES[index].phase), detailScale);
    node.setAttribute("cx", particle.x.toFixed(2));
    node.setAttribute("cy", particle.y.toFixed(2));
  });
}

function normalizeRoseProgress(progress: number) {
  return ((progress % 1) + 1) % 1;
}

function getRoseDetailScale(elapsed: number) {
  const pulseProgress = (elapsed % 4300) / 4300;
  return 0.52 + ((Math.sin(pulseProgress * Math.PI * 2 + 0.55) + 1) / 2) * 0.48;
}

function roseRadius(detailScale: number) {
  const a = 9.2 + detailScale * 0.6;
  return a * (0.72 + detailScale * 0.28);
}

function getRosePoint(progress: number, detailScale: number) {
  const t = progress * Math.PI * 2;
  const r = roseRadius(detailScale) * Math.cos(4 * t);

  return {
    x: 50 + Math.cos(t) * r * 3.25,
    y: 50 + Math.sin(t) * r * 3.25,
  };
}

function buildRosePath(detailScale: number, steps = 360) {
  return Array.from({ length: steps + 1 }, (_, index) => {
    const point = getRosePoint(index / steps, detailScale);
    return `${index === 0 ? "M" : "L"} ${point.x.toFixed(2)} ${point.y.toFixed(2)}`;
  }).join(" ");
}
