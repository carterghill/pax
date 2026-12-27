import { useEffect, useRef, useState } from "react";
import { convertFileSrc, invoke } from "@tauri-apps/api/core";
import { listen, UnlistenFn } from "@tauri-apps/api/event";
import { Monitor, Loader2 } from "lucide-react";
import { useTheme } from "../theme/ThemeContext";
import { registerOverlay, unregisterOverlay } from "../hooks/useOverlayObstruction";

/**
 * ScreenShareViewer — dual-path video renderer.
 *
 * Native GPU path (Windows):
 *   Rust renders decoded I420 frames directly to a native HWND overlay
 *   using wgpu.  This component just reports its bounding rect so Rust
 *   can position the overlay to match.  Zero IPC for frame data.
 *
 * WebGL fallback (Linux, or if native init fails):
 *   Fetches packed I420 frames via paxvideo:// protocol and renders
 *   with a YUV→RGB WebGL shader.  Same as before.
 */

interface ScreenShareViewerProps {
  active: boolean;
  camera?: boolean;
  localCamera?: boolean;
  avatar?: boolean;
  identity: string;
}

/** Match `backgroundColor: palette.bgPrimary` for the native GPU letterbox clear (DX12 is opaque-only). */
function bgPrimaryToRgb01(hex: string): { r: number; g: number; b: number } {
  const fallback = { r: 49 / 255, g: 51 / 255, b: 56 / 255 };
  const h = hex.trim().replace(/^#/, "");
  const x = (s: string) => parseInt(s, 16) / 255;
  let out: { r: number; g: number; b: number };
  if (h.length === 3) {
    out = { r: x(h[0] + h[0]), g: x(h[1] + h[1]), b: x(h[2] + h[2]) };
  } else if (h.length === 6) {
    out = { r: x(h.slice(0, 2)), g: x(h.slice(2, 4)), b: x(h.slice(4, 6)) };
  } else {
    return fallback;
  }
  return Number.isFinite(out.r) && Number.isFinite(out.g) && Number.isFinite(out.b) ? out : fallback;
}

// ─── Native overlay support detection (cached) ─────────────────────────────

let _nativeSupported: boolean | null = null;
async function isNativeOverlaySupported(): Promise<boolean> {
  if (_nativeSupported !== null) return _nativeSupported;
  try {
    _nativeSupported = await invoke<boolean>("overlay_is_supported");
  } catch {
    _nativeSupported = false;
  }
  return _nativeSupported;
}

// ─── WebGL YUV Renderer (fallback) ─────────────────────────────────────────

const VERTEX_SRC = `
  attribute vec2 a_pos;
  varying vec2 v_uv;
  void main() {
    v_uv = a_pos * 0.5 + 0.5;
    v_uv.y = 1.0 - v_uv.y;
    gl_Position = vec4(a_pos, 0.0, 1.0);
  }
`;

const FRAGMENT_SRC = `
  precision mediump float;
  varying vec2 v_uv;
  uniform sampler2D u_y;
  uniform sampler2D u_u;
  uniform sampler2D u_v;
  void main() {
    float y = texture2D(u_y, v_uv).r;
    float u = texture2D(u_u, v_uv).r - 0.5;
    float v = texture2D(u_v, v_uv).r - 0.5;
    float r = y + 1.402 * v;
    float g = y - 0.344 * u - 0.714 * v;
    float b = y + 1.772 * u;
    gl_FragColor = vec4(r, g, b, 1.0);
  }
`;

interface GlState {
  gl: WebGLRenderingContext;
  program: WebGLProgram;
  texY: WebGLTexture;
  texU: WebGLTexture;
  texV: WebGLTexture;
  currentW: number;
  currentH: number;
}

/** Properly release all WebGL resources to prevent GPU memory leaks. */
function destroyGl(state: GlState) {
  const { gl, texY, texU, texV, program } = state;
  gl.deleteTexture(texY);
  gl.deleteTexture(texU);
  gl.deleteTexture(texV);
  gl.deleteProgram(program);
  // Lose the context entirely to reclaim all GPU-side memory immediately
  const ext = gl.getExtension("WEBGL_lose_context");
  if (ext) ext.loseContext();
}

function initGl(canvas: HTMLCanvasElement): GlState | null {
  const gl = canvas.getContext("webgl", {
    antialias: false,
    alpha: false,
    depth: false,
    stencil: false,
    preserveDrawingBuffer: false,
  });
  if (!gl) return null;

  const vs = gl.createShader(gl.VERTEX_SHADER)!;
  gl.shaderSource(vs, VERTEX_SRC);
  gl.compileShader(vs);

  const fs = gl.createShader(gl.FRAGMENT_SHADER)!;
  gl.shaderSource(fs, FRAGMENT_SRC);
  gl.compileShader(fs);

  const program = gl.createProgram()!;
  gl.attachShader(program, vs);
  gl.attachShader(program, fs);
  gl.linkProgram(program);
  gl.useProgram(program);

  const buf = gl.createBuffer();
  gl.bindBuffer(gl.ARRAY_BUFFER, buf);
  gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([
    -1, -1,  1, -1,  -1, 1,
    -1,  1,  1, -1,   1, 1,
  ]), gl.STATIC_DRAW);

  const aPos = gl.getAttribLocation(program, "a_pos");
  gl.enableVertexAttribArray(aPos);
  gl.vertexAttribPointer(aPos, 2, gl.FLOAT, false, 0, 0);

  gl.uniform1i(gl.getUniformLocation(program, "u_y"), 0);
  gl.uniform1i(gl.getUniformLocation(program, "u_u"), 1);
  gl.uniform1i(gl.getUniformLocation(program, "u_v"), 2);
  gl.pixelStorei(gl.UNPACK_ALIGNMENT, 1);

  const texY = createLuminanceTexture(gl);
  const texU = createLuminanceTexture(gl);
  const texV = createLuminanceTexture(gl);

  return { gl, program, texY, texU, texV, currentW: 0, currentH: 0 };
}

function createLuminanceTexture(gl: WebGLRenderingContext): WebGLTexture {
  const tex = gl.createTexture()!;
  gl.bindTexture(gl.TEXTURE_2D, tex);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
  return tex;
}

function uploadAndDraw(state: GlState, buf: ArrayBuffer, width: number, height: number) {
  const { gl, texY, texU, texV } = state;

  const ySize = width * height;
  const cw = width >> 1;
  const ch = height >> 1;
  const uvSize = cw * ch;

  const yData = new Uint8Array(buf, 8, ySize);
  const uData = new Uint8Array(buf, 8 + ySize, uvSize);
  const vData = new Uint8Array(buf, 8 + ySize + uvSize, uvSize);

  const dimsChanged = state.currentW !== width || state.currentH !== height;
  if (dimsChanged) {
    gl.canvas.width = width;
    gl.canvas.height = height;
    gl.viewport(0, 0, width, height);
    state.currentW = width;
    state.currentH = height;
  }

  if (dimsChanged) {
    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(gl.TEXTURE_2D, texY);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.LUMINANCE, width, height, 0, gl.LUMINANCE, gl.UNSIGNED_BYTE, yData);
    gl.activeTexture(gl.TEXTURE1);
    gl.bindTexture(gl.TEXTURE_2D, texU);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.LUMINANCE, cw, ch, 0, gl.LUMINANCE, gl.UNSIGNED_BYTE, uData);
    gl.activeTexture(gl.TEXTURE2);
    gl.bindTexture(gl.TEXTURE_2D, texV);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.LUMINANCE, cw, ch, 0, gl.LUMINANCE, gl.UNSIGNED_BYTE, vData);
  } else {
    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(gl.TEXTURE_2D, texY);
    gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, width, height, gl.LUMINANCE, gl.UNSIGNED_BYTE, yData);
    gl.activeTexture(gl.TEXTURE1);
    gl.bindTexture(gl.TEXTURE_2D, texU);
    gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, cw, ch, gl.LUMINANCE, gl.UNSIGNED_BYTE, uData);
    gl.activeTexture(gl.TEXTURE2);
    gl.bindTexture(gl.TEXTURE_2D, texV);
    gl.texSubImage2D(gl.TEXTURE_2D, 0, 0, 0, cw, ch, gl.LUMINANCE, gl.UNSIGNED_BYTE, vData);
  }

  gl.drawArrays(gl.TRIANGLES, 0, 6);
}

// ─── Component ──────────────────────────────────────────────────────────────

export default function ScreenShareViewer({ active, identity, camera = false, localCamera = false, avatar = false }: ScreenShareViewerProps) {
  const { palette, spacing, typography } = useTheme();
  const containerRef = useRef<HTMLDivElement>(null);
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const glStateRef = useRef<GlState | null>(null);
  const [loading, setLoading] = useState(true);
  const [useNative, setUseNative] = useState<boolean | null>(camera ? false : null); // null = detecting
  const loadingRef = useRef(true);

  // ── Detect native overlay support ────────────────────────────────
  useEffect(() => {
    if (camera) return;
    isNativeOverlaySupported().then((supported) => {
      console.log("[ScreenShareViewer] Native overlay supported:", supported);
      setUseNative(supported);
    });
  }, [camera]);

  // ── Native overlay: letterbox color (theme) — cheap, not on every resize tick ──
  useEffect(() => {
    if (!active || !identity || useNative !== true) return;
    const { r, g, b } = bgPrimaryToRgb01(palette.bgPrimary);
    invoke("overlay_set_letterbox_color", { identity, r, g, b }).catch((e) =>
      console.error("[ScreenShareViewer] overlay_set_letterbox_color failed:", e),
    );
  }, [palette.bgPrimary, active, identity, useNative]);

  // ── Native overlay: report HWND geometry (throttled — no perpetual rAF) ─────
  useEffect(() => {
    if (!active || !identity || useNative !== true || !containerRef.current) return;

    registerOverlay(identity, containerRef.current);

    let mounted = true;
    let firstRect = true;
    let lastGeoAt = 0;
    let geoTimer: ReturnType<typeof setTimeout> | null = null;
    /** Min ms between `overlay_set_rect` IPC during drag-resize / layout churn */
    const GEO_MIN_MS = 48;

    const reportGeometry = () => {
      const el = containerRef.current;
      if (!el || !mounted) return;
      const rect = el.getBoundingClientRect();
      const dpr = window.devicePixelRatio || 1;
      const x = Math.round(rect.left * dpr);
      const y = Math.round(rect.top * dpr);
      const w = Math.round(rect.width * dpr);
      const h = Math.round(rect.height * dpr);
      if (w <= 0 || h <= 0) return;
      invoke("overlay_set_rect", { identity, x, y, w, h }).catch((e) =>
        console.error("[ScreenShareViewer] overlay_set_rect failed:", e),
      );
      if (firstRect) {
        firstRect = false;
        invoke("overlay_set_visible", { identity, visible: true }).catch((e) =>
          console.error("[ScreenShareViewer] overlay_set_visible failed:", e),
        );
        setLoading(false);
        loadingRef.current = false;
      }
    };

    const scheduleGeometry = () => {
      const now = performance.now();
      const run = () => {
        lastGeoAt = performance.now();
        geoTimer = null;
        reportGeometry();
      };
      if (now - lastGeoAt >= GEO_MIN_MS) {
        if (geoTimer !== null) {
          clearTimeout(geoTimer);
          geoTimer = null;
        }
        run();
      } else if (geoTimer === null) {
        geoTimer = setTimeout(run, GEO_MIN_MS - (now - lastGeoAt));
      }
    };

    reportGeometry();
    lastGeoAt = performance.now();

    /** Browsers defer timers while hidden; clear so they don't all fire at once on return. */
    const clearGeoTimer = () => {
      if (geoTimer !== null) {
        clearTimeout(geoTimer);
        geoTimer = null;
      }
    };

    const onVisibility = () => {
      if (document.visibilityState === "hidden") clearGeoTimer();
    };

    /** Desktop focus loss (Alt-Tab) doesn't fire visibilitychange; handle explicitly. */
    const onBlur = () => clearGeoTimer();
    const onFocusReturn = () => scheduleGeometry();

    const observer = new ResizeObserver(() => scheduleGeometry());
    observer.observe(containerRef.current);

    const onWinResize = () => scheduleGeometry();
    window.addEventListener("resize", onWinResize);

    let scrollCoalesce = false;
    const onScroll = () => {
      if (scrollCoalesce) return;
      scrollCoalesce = true;
      requestAnimationFrame(() => {
        scrollCoalesce = false;
        scheduleGeometry();
      });
    };
    window.addEventListener("scroll", onScroll, { capture: true, passive: true });

    document.addEventListener("visibilitychange", onVisibility);
    window.addEventListener("blur", onBlur);
    window.addEventListener("focus", onFocusReturn);

    return () => {
      mounted = false;
      observer.disconnect();
      window.removeEventListener("resize", onWinResize);
      window.removeEventListener("scroll", onScroll, { capture: true });
      document.removeEventListener("visibilitychange", onVisibility);
      window.removeEventListener("blur", onBlur);
      window.removeEventListener("focus", onFocusReturn);
      clearGeoTimer();
      unregisterOverlay(identity);
      invoke("overlay_set_visible", { identity, visible: false }).catch(() => {});
    };
  }, [active, identity, useNative]);

  // ── WebGL fallback: steady presentation clock ────────────────────
  useEffect(() => {
    if (!active || !identity || useNative !== false) return;

    let mounted = true;
    let frameAvailable = true;
    let fetchInFlight = false;
    let lastCameraFrame = "0";
    let lastFetch = -Infinity;
    let rafId = 0;
    let unlisten: UnlistenFn | null = null;
    const encodedId = encodeURIComponent(identity);
    const frameUrl = localCamera ? "" : convertFileSrc("frame", "paxvideo");
    const resizeUrl = localCamera ? "" : convertFileSrc("resize", "paxvideo");

    // Debounced resize reporting for protocol path
    const reportSize = () => {
      const el = containerRef.current;
      if (!el) return;
      const rect = el.getBoundingClientRect();
      const dpr = window.devicePixelRatio || 1;
      const w = Math.round(rect.width * dpr);
      const h = Math.round(rect.height * dpr);
      if (w > 0 && h > 0) {
        fetch(`${resizeUrl}?id=${encodedId}&w=${w}&h=${h}`).catch(() => {});
      }
    };
    if (!localCamera) reportSize();
    let resizeTimer: ReturnType<typeof setTimeout> | null = null;
    const resizeObs = !localCamera && containerRef.current
      ? new ResizeObserver(() => {
          if (resizeTimer) clearTimeout(resizeTimer);
          resizeTimer = setTimeout(reportSize, 150);
        })
      : null;
    if (resizeObs && containerRef.current) resizeObs.observe(containerRef.current);

    const tick = (now: number) => {
      if (!mounted) return;
      rafId = requestAnimationFrame(tick);
      if (document.hidden || fetchInFlight) return;
      // An interrupted request can leave a frame pending without a new notification.
      if (localCamera ? now - lastFetch < 1000 / 15 - 1 : !frameAvailable && now - lastFetch < 1000) return;
      frameAvailable = false;
      fetchInFlight = true;
      lastFetch = now;

      (async () => {
        try {
          let buf: ArrayBuffer;
          if (localCamera) {
            buf = await invoke<ArrayBuffer>("local_camera_preview", { cameraId: identity });
          } else {
            const after = camera ? `&after=${lastCameraFrame}` : "";
            const resp = await fetch(`${frameUrl}?id=${encodedId}${after}`);
            if (!mounted || resp.status === 204 || !resp.ok) { resp.body?.cancel(); return; }
            buf = await resp.arrayBuffer();
            if (camera) lastCameraFrame = resp.headers.get("x-frame-number") ?? "0";
          }
          if (!mounted) return;
          if (buf.byteLength < 8) return;

          const header = new DataView(buf, 0, 8);
          const width = header.getUint32(0, true);
          const height = header.getUint32(4, true);

          const ySize = width * height;
          const uvSize = (width >> 1) * (height >> 1);
          const expectedSize = 8 + ySize + uvSize * 2;
          if (buf.byteLength < expectedSize || width === 0 || height === 0) return;

          if (!glStateRef.current) {
            const canvas = canvasRef.current;
            if (canvas) glStateRef.current = initGl(canvas);
          }

          const glState = glStateRef.current;
          if (!glState) return;

          uploadAndDraw(glState, buf, width, height);

          if (loadingRef.current) {
            loadingRef.current = false;
            setLoading(false);
          }
        } catch {
          // Expected during start/stop transitions
        } finally {
          fetchInFlight = false;
        }
      })();
    };

    rafId = requestAnimationFrame(tick);

    if (!localCamera) listen<{ id: string }>("screen-share-frame-ready", (event) => {
      if (event.payload.id === identity) {
        frameAvailable = true;
      }
    }).then((fn) => {
      if (!mounted) { fn(); return; }
      unlisten = fn;
      frameAvailable = true;
    }).catch((error) => console.warn("Could not subscribe to screen share frames:", error));

    return () => {
      mounted = false;
      cancelAnimationFrame(rafId);
      if (unlisten) unlisten();
      if (resizeObs) resizeObs.disconnect();
      if (resizeTimer) clearTimeout(resizeTimer);
      if (glStateRef.current) destroyGl(glStateRef.current);
      glStateRef.current = null;
      loadingRef.current = true;
      if (!localCamera) fetch(`${resizeUrl}?id=${encodeURIComponent(identity)}&w=0&h=0`).catch(() => {});
    };
  }, [active, identity, useNative, camera, localCamera]);

  if (!active) return null;

  return (
    <div
      ref={containerRef}
      style={{
        flex: 1,
        width: "100%",
        height: "100%",
        display: "flex",
        alignItems: "center",
        justifyContent: "center",
        backgroundColor: localCamera ? "transparent" : palette.bgPrimary,
        position: "relative",
        overflow: "hidden",
      }}
    >
      {/* Loading spinner */}
      {loading && !localCamera && (
        <div
          style={{
            display: "flex",
            flexDirection: "column",
            alignItems: "center",
            gap: spacing.unit * 2,
            color: palette.textSecondary,
          }}
        >
          <Loader2
            size={32}
            color={palette.textSecondary}
            style={{ animation: "spin 1s linear infinite" }}
          />
          {!avatar && <span style={{ fontSize: typography.fontSizeSmall }}>
            {useNative === null
              ? "Initializing..."
              : useNative
                ? "Waiting for native video..."
                : "Waiting for video..."}
          </span>}
        </div>
      )}

      {/* Native path: layout anchor div — HWND renders on top */}
      {useNative === true && !loading && (
        <div style={{ width: "100%", height: "100%" }} />
      )}

      {/* WebGL fallback path: canvas */}
      {useNative === false && (
        <canvas
          ref={canvasRef}
          aria-label={localCamera ? "Your camera" : undefined}
          style={{
            transform: localCamera ? "scaleX(-1)" : undefined,
            maxWidth: "100%",
            maxHeight: "100%",
            width: camera ? "100%" : undefined,
            height: camera ? "100%" : undefined,
            objectFit: avatar ? "cover" : "contain",
            display: loading ? "none" : "block",
          }}
        />
      )}

      {/* Resolution/mode badge */}
      {!loading && !camera && (
        <div
          style={{
            position: "absolute",
            bottom: spacing.unit,
            right: spacing.unit * 2,
            fontSize: typography.fontSizeSmall - 1,
            color: palette.textSecondary,
            opacity: 0.6,
            display: "flex",
            alignItems: "center",
            gap: spacing.unit,
            // Ensure badge renders above the native overlay
            zIndex: 10,
            pointerEvents: "none",
          }}
        >
          <Monitor size={10} />
          {useNative ? "Native GPU" : "WebGL"}
        </div>
      )}
    </div>
  );
}
