// Geometry and motion for the workshop console. React owns the data, the words
// and the flat panels. This module owns the 3D floor engine, the SVG mechanisms
// and the single animation clock. Presentation state is written as classes and
// attributes, so the stylesheet owns every colour and transition. Every node is
// built with createElementNS and textContent; nothing parses markup.
import {
  componentNames,
  harnessNames,
  layerNames,
  projectionLabels,
} from "../vocab";

type Vec = number[];
type Spec<T> = T | (() => T);
/** One line of plate text and its tone. */
export type Line = [string, string];

export interface GaugeView {
  ratio: number;
  tone: string;
  text: string;
  /** Advisory telemetry: never a reason to flag the machine. */
  diagnostic?: boolean;
}
export interface HostIssue {
  tone: string;
  label: string;
  detail: string;
  command?: string;
}
export interface HostView {
  id: string;
  title: string;
  profile: string;
  roles: string[];
  capabilities: string[];
  health: string;
  tone: string;
  red: boolean;
  outline: string;
  offline: boolean;
  plate: Line[];
  tip: string[];
  load: GaugeView | null;
  issues: HostIssue[];
  badge: Line | null;
  gauges: Record<string, GaugeView> | null;
  workers: {
    max: number;
    open: boolean | null;
    active: number | null;
    text: string;
  };
  harnesses: { name: string; present: boolean; label: string }[];
  trace: "primary" | "export" | "none";
  redactor: boolean;
  words: {
    loopback: string;
    redactor: string;
    stamp: string;
    valveTip: string[];
    collector: string;
    store: string;
    control: string;
    capabilities: string;
  };
  summary: string;
}
export interface FloorLink {
  from: string;
  to: string;
  type: "control" | "ssh" | "trace";
  label: string;
  tip: string[];
  paused?: boolean;
  still?: boolean;
}
export interface ManifoldView {
  kind: string;
  title: string;
  tone: string;
  plate: Line[];
  tip: string[];
}
export interface ProviderView {
  id: string;
  label: string;
  status: string;
  short: string;
  tone: string;
  percent: number | null;
  level: number;
  locked: boolean;
  reading: string;
  windowsSummary: string;
  plate: Line[];
  tip: string[];
}
export interface FloorAlert {
  kind: string;
  id: string;
  tone: string;
  mark: string;
}
export interface FloorModel {
  hosts: HostView[];
  links: FloorLink[];
  manifolds: ManifoldView[];
  providers: ProviderView[];
  alerts: FloorAlert[];
  github: { label: string; plate: Line[]; tip: string[] } | null;
  words: { tailnet: string; external: string };
  signature: string;
}
export interface FloorCallbacks {
  pick?: (kind: string, id: string) => void;
  focus?: (id: string | null) => void;
}
export type LayerName = "boundaries" | "ssh" | "trace" | "quota" | "alerts";
/** A mounted mechanism: its root node and, when it moves, its clock step. */
export interface Mechanism {
  root: SVGElement;
  /**
   * Continuous motion, only while work is in flight. An idle diagram omits it
   * and renders one static frame, so nothing loops at idle.
   */
  tick?: (dt: number, t: number) => void;
}

interface Geo {
  v: number[];
  e: number[];
  vert(p: Vec, n: Vec): void;
  tri(a: Vec, b: Vec, c: Vec, n?: Vec): void;
  quad(a: Vec, b: Vec, c: Vec, d: Vec): void;
  line(a: Vec, b: Vec, from?: number): number;
  loop(points: Vec[], open?: boolean): void;
  map(turn: (p: Vec, normal: boolean) => Vec): Geo;
}
interface Mesh {
  edges: Float32Array;
  count: number;
  lineCount: number;
  vao?: WebGLVertexArrayObject | null;
  lineVao?: WebGLVertexArrayObject | null;
}
interface PartOptions {
  emis?: Spec<number>;
  alpha?: Spec<number>;
  edge?: Spec<string> | null;
  layer?: string | null;
  host?: string;
  grid?: number;
  dash?: number;
  rx?: number;
  ry?: number;
  rz?: number;
  show?: () => boolean;
}
interface Part extends PartOptions {
  mesh: Mesh;
  m: Float32Array;
  color: Spec<string>;
  emis: Spec<number>;
  alpha: Spec<number>;
  edge: Spec<string> | null;
  layer: string | null;
  a: number;
  tick?: (dt: number) => void;
}
interface Shown {
  layer?: string | null;
  show?: () => boolean;
}
interface Pick extends Shown {
  kind: string;
  id: string;
  sphere?: [Vec, number];
  box?: [Vec, Vec];
  path?: Vec[];
  tip: () => string[];
  host?: string;
}
interface Flow extends Shown {
  type: string;
  path: Vec[];
  run: number[];
  total: number;
  beads: number;
  speed: number;
  valve: number;
  streak?: number;
  live: () => boolean;
  redacted: () => boolean;
}
interface Glow extends Shown {
  at: Vec;
  size: number;
  color: Spec<string>;
  host?: string;
  pulse: () => number;
}
// Display-list entries differ by kind (tag, stamp, plate, zone, callout, beacon), so their extra fields stay open.
type Label = Shown & { kind: string; at: Vec; host?: string } & Record<
    string,
    any
  >;
interface HostState {
  id: string;
  view: HostView;
  x: number;
  z: number;
  ports: Record<string, Vec>;
  needles: number[];
  load: number;
  spin: number;
  rail?: Vec[];
}
interface ManifoldState {
  kind: string;
  view: ManifoldView;
  layer: string;
  port: Vec;
}
interface Program {
  linked: WebGLProgram;
  uniforms: Record<string, WebGLUniformLocation | null>;
}
interface Subscriber {
  active: () => boolean;
  tick: (dt: number, t: number) => void;
}

const SVG_NS = "http://www.w3.org/2000/svg";
/** Build one SVG node. Text is assigned as textContent, never parsed. */
export function svg(
  tag: string,
  attributes: Record<string, string | number> = {},
  text?: string,
): SVGElement {
  const node = document.createElementNS(SVG_NS, tag);
  for (const [name, value] of Object.entries(attributes))
    node.setAttribute(name, String(value));
  if (text !== undefined) node.textContent = text;
  return node;
}

const TAU = Math.PI * 2;
export const fix = (value: number) => Number(value.toFixed(2));
const lerp = (a: number, b: number, t: number) => a + (b - a) * t;
export const clamp = (ratio: number | null | undefined) =>
  Math.min(1, Math.max(0, ratio || 0));
// Levels are quantised to 5% steps so the stylesheet can own the transform.
export const lvl = (ratio: number) => `lvl-${Math.round(clamp(ratio) * 20)}`;

// One clock drives every continuous motion. It runs only while the page is
// visible and the operator has not asked for reduced motion. A paused clock
// still paints one still frame, so data and camera changes stay visible.
export const Motion = (() => {
  const reduce = window.matchMedia("(prefers-reduced-motion: reduce)");
  const subscribers = new Set<Subscriber>();
  let handle = 0;
  let last = 0;
  const ok = () => !reduce.matches && !document.hidden;
  const schedule = () => {
    handle = requestAnimationFrame(frame);
  };
  function frame(now: number) {
    handle = 0;
    if (!ok()) return still();
    const dt = Math.min(0.05, Math.max(0, (now - last) / 1000));
    last = now;
    let live = false;
    for (const subscriber of subscribers) {
      if (!subscriber.active()) continue;
      subscriber.tick(dt, now / 1000);
      live = true;
    }
    if (live) schedule();
  }
  function still() {
    if (document.hidden) return;
    for (const subscriber of subscribers)
      if (subscriber.active()) subscriber.tick(0, 0);
  }
  function kick() {
    if (!ok()) return still();
    if (handle) return;
    last = performance.now();
    schedule();
  }
  reduce.addEventListener("change", kick);
  document.addEventListener("visibilitychange", kick);
  return {
    kick,
    add(subscriber: Subscriber) {
      subscribers.add(subscriber);
      kick();
      return () => {
        subscribers.delete(subscriber);
      };
    },
  };
})();

function setTone(node: Element, tone: string) {
  for (const name of ["good", "warn", "bad", "pending"])
    node.classList.toggle(name, name === tone);
}

function activate(action: () => void) {
  return (event: KeyboardEvent) => {
    if (event.key === "Enter" || event.key === " ") {
      event.preventDefault();
      event.stopPropagation();
      action();
    }
  };
}

// An SVG group that behaves as a button.
export function hotspot(label: string, action: () => void, cssClass = "") {
  const group = svg("g", {
    class: `hot ${cssClass}`,
    role: "button",
    tabindex: "0",
    "aria-label": label,
  });
  group.append(svg("title", {}, label));
  group.addEventListener("click", action);
  group.addEventListener("keydown", activate(action) as EventListener);
  return group;
}

// Involute spur gear outline, counter-clockwise, with tooth 0 centred on +x.
// The 3D flywheels and the SVG gears share this profile.
function gearOutline(teeth: number, module: number): Vec[] {
  const pressure = Math.PI / 9;
  const pitch = (module * teeth) / 2;
  const base = pitch * Math.cos(pressure);
  const tip = pitch + module;
  const root = pitch - 1.25 * module;
  const half = Math.PI / (2 * teeth) + Math.tan(pressure) - pressure;
  const tipAt = Math.sqrt((tip / base) ** 2 - 1);
  const rootAt = root > base ? Math.sqrt((root / base) ** 2 - 1) : 0;
  const points: Vec[] = [];
  const polar = (radius: number, angle: number) => [
    radius * Math.cos(angle),
    radius * Math.sin(angle),
  ];
  for (let tooth = 0; tooth < teeth; tooth += 1) {
    const mid = (tooth * TAU) / teeth;
    const flank = (side: number) =>
      [0, 1, 2, 3, 4].map((step) => {
        const t = lerp(rootAt, tipAt, step / 4);
        return polar(
          base * Math.hypot(1, t),
          mid + side * (half - (t - Math.atan(t))),
        );
      });
    if (root < base) points.push(polar(root, mid - half));
    points.push(...flank(-1), ...flank(1).reverse());
    if (root < base) points.push(polar(root, mid + half));
    points.push(polar(root, mid + Math.PI / teeth));
  }
  return points;
}

export function gearPath(teeth: number, module: number, bore: number) {
  const outline = gearOutline(teeth, module)
    .map(([x, y]) => `${fix(x)} ${fix(y)}`)
    .join("L");
  return `M${outline}ZM${bore} 0A${bore} ${bore} 0 1 0 ${-bore} 0A${bore} ${bore} 0 1 0 ${bore} 0Z`;
}

// The angle of a driven gear that keeps its teeth meshed with the driver.
// `toward` is the direction from the driver to the driven gear.
function meshAngle(
  driver: number,
  driverTeeth: number,
  drivenTeeth: number,
  toward: number,
) {
  return (
    toward +
    Math.PI -
    Math.PI / drivenTeeth -
    (driverTeeth / drivenTeeth) * (driver - toward)
  );
}

// ---------------------------------------------------------------------------
// 3D floor engine: WebGL2 for lit geometry, a 2D canvas for ink and labels.
// ---------------------------------------------------------------------------

function mTRS(
  x: number,
  y: number,
  z: number,
  rx = 0,
  ry = 0,
  rz = 0,
  sx = 1,
  sy = sx,
  sz = sx,
  out: Float32Array = new Float32Array(16),
): Float32Array {
  const cx = Math.cos(rx),
    ax = Math.sin(rx),
    cy = Math.cos(ry),
    ay = Math.sin(ry),
    cz = Math.cos(rz),
    az = Math.sin(rz);
  out[0] = (cy * cz + ay * ax * az) * sx;
  out[1] = cx * az * sx;
  out[2] = (cy * ax * az - ay * cz) * sx;
  out[3] = 0;
  out[4] = (ay * ax * cz - cy * az) * sy;
  out[5] = cx * cz * sy;
  out[6] = (ay * az + cy * ax * cz) * sy;
  out[7] = 0;
  out[8] = ay * cx * sz;
  out[9] = -ax * sz;
  out[10] = cy * cx * sz;
  out[11] = 0;
  out[12] = x;
  out[13] = y;
  out[14] = z;
  out[15] = 1;
  return out;
}

function mMul(a: Float32Array, b: Float32Array, out: Float32Array) {
  for (let column = 0; column < 4; column += 1) {
    for (let row = 0; row < 4; row += 1) {
      out[column * 4 + row] =
        a[row] * b[column * 4] +
        a[4 + row] * b[column * 4 + 1] +
        a[8 + row] * b[column * 4 + 2] +
        a[12 + row] * b[column * 4 + 3];
    }
  }
  return out;
}

const vSub = (a: Vec, b: Vec): Vec => [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
const vCross = (a: Vec, b: Vec): Vec => [
  a[1] * b[2] - a[2] * b[1],
  a[2] * b[0] - a[0] * b[2],
  a[0] * b[1] - a[1] * b[0],
];
const vDot = (a: Vec, b: Vec) => a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
function vUnit(v: Vec): Vec {
  const length = Math.hypot(v[0], v[1], v[2]) || 1;
  return [v[0] / length, v[1] / length, v[2] / length];
}
const ring = (count: number, radius: number, phase = 0): Vec[] =>
  Array.from({ length: count }, (_, index) => [
    radius * Math.cos(phase + (index * TAU) / count),
    radius * Math.sin(phase + (index * TAU) / count),
  ]);

// A geometry under construction: lit triangles and inked edge segments.
function geo(): Geo {
  const v: number[] = [];
  const e: number[] = [];
  const g: Geo = {
    v,
    e,
    vert(p, n) {
      v.push(p[0], p[1], p[2], n[0], n[1], n[2]);
    },
    tri(a, b, c, n = vUnit(vCross(vSub(b, a), vSub(c, a)))) {
      g.vert(a, n);
      g.vert(b, n);
      g.vert(c, n);
    },
    quad(a, b, c, d) {
      const n = vUnit(vCross(vSub(b, a), vSub(d, a)));
      g.tri(a, b, c, n);
      g.tri(a, c, d, n);
    },
    line(a, b, from = 0) {
      const to = from + Math.hypot(b[0] - a[0], b[1] - a[1], b[2] - a[2]);
      e.push(a[0], a[1], a[2], from, b[0], b[1], b[2], to);
      return to;
    },
    loop(points, open) {
      let run = 0;
      const last = points.length - (open ? 1 : 0);
      for (let index = 0; index < last; index += 1)
        run = g.line(points[index], points[(index + 1) % points.length], run);
    },
    // Re-express every position and normal, for example to stand a part upright.
    map(turn) {
      for (let index = 0; index < v.length; index += 3)
        v.splice(index, 3, ...turn(v.slice(index, index + 3), index % 6 === 3));
      for (let index = 0; index < e.length; index += 4)
        e.splice(index, 3, ...turn(e.slice(index, index + 3), false));
      return g;
    },
  };
  return g;
}

// A box centred on x and z with its base at y = 0. `chamfer` bevels the top.
function gBox(width: number, height: number, depth: number, chamfer = 0) {
  const g = geo();
  const x = width / 2,
    z = depth / 2,
    shoulder = height - chamfer;
  const base = [
    [-x, 0, -z],
    [x, 0, -z],
    [x, 0, z],
    [-x, 0, z],
  ];
  const mid = base.map(([px, , pz]) => [px, shoulder, pz]);
  const top = base.map(([px, , pz]) => [
    px - Math.sign(px) * chamfer,
    height,
    pz - Math.sign(pz) * chamfer,
  ]);
  for (let index = 0; index < 4; index += 1) {
    const next = (index + 1) % 4;
    g.quad(base[index], base[next], mid[next], mid[index]);
    g.line(base[index], base[next]);
    g.line(base[index], mid[index]);
    g.line(top[index], top[next]);
    if (chamfer) {
      g.quad(mid[index], mid[next], top[next], top[index]);
      g.line(mid[index], mid[next]);
    }
  }
  g.quad(top[0], top[1], top[2], top[3]);
  return g;
}

// Extrude an outline that is star-shaped about the origin, in the x/z plane.
function gPrism(outline: Vec[], height: number, y = 0, capless = false) {
  const g = geo();
  const count = outline.length;
  const at = (index: number, level: number) => [
    outline[index % count][0],
    level,
    outline[index % count][1],
  ];
  for (let index = 0; index < count; index += 1) {
    g.quad(
      at(index, y),
      at(index + 1, y),
      at(index + 1, y + height),
      at(index, y + height),
    );
    if (!capless)
      g.tri(
        [0, y + height, 0],
        at(index, y + height),
        at(index + 1, y + height),
        [0, 1, 0],
      );
  }
  g.loop(outline.map((_, index) => at(index, y + height)));
  g.loop(outline.map((_, index) => at(index, y)));
  return g;
}

function gTorus(major: number, minor: number, segments = 28, sides = 8) {
  const g = geo();
  const point = (i: number, j: number): [Vec, Vec] => {
    const a = (i * TAU) / segments,
      b = (j * TAU) / sides;
    const n = [
      Math.cos(a) * Math.cos(b),
      Math.sin(b),
      Math.sin(a) * Math.cos(b),
    ];
    return [
      [
        (major + minor * Math.cos(b)) * Math.cos(a),
        minor * Math.sin(b),
        (major + minor * Math.cos(b)) * Math.sin(a),
      ],
      n,
    ];
  };
  for (let i = 0; i < segments; i += 1) {
    for (let j = 0; j < sides; j += 1) {
      const [a, b, c, d] = [
        point(i, j),
        point(i + 1, j),
        point(i + 1, j + 1),
        point(i, j + 1),
      ];
      for (const [p, n] of [a, b, c, a, c, d]) g.vert(p, n);
    }
  }
  g.loop(ring(segments, major + minor).map(([x, z]) => [x, 0, z]));
  return g;
}

// A round pipe swept along a polyline. The centre line doubles as its ink.
function gTube(path: Vec[], radius: number, sides = 6) {
  const g = geo();
  const rings = path.map((point, index) => {
    const tangent = vUnit(
      vSub(
        path[Math.min(index + 1, path.length - 1)],
        path[Math.max(index - 1, 0)],
      ),
    );
    let side = vCross(tangent, [0, 1, 0]);
    if (Math.hypot(...side) < 0.05) side = [1, 0, 0];
    side = vUnit(side);
    const up = vCross(side, tangent);
    return ring(sides, 1).map(([c, s]): [Vec, Vec] => {
      const n = [
        side[0] * c + up[0] * s,
        side[1] * c + up[1] * s,
        side[2] * c + up[2] * s,
      ];
      return [
        [
          point[0] + n[0] * radius,
          point[1] + n[1] * radius,
          point[2] + n[2] * radius,
        ],
        n,
      ];
    });
  });
  for (let index = 0; index + 1 < rings.length; index += 1) {
    for (let side = 0; side < sides; side += 1) {
      const next = (side + 1) % sides;
      const [a, b, c, d] = [
        rings[index][side],
        rings[index + 1][side],
        rings[index + 1][next],
        rings[index][next],
      ];
      for (const [p, n] of [a, b, c, a, c, d]) g.vert(p, n);
    }
  }
  g.loop(path, true);
  return g;
}

// A parabolic span between two points, lifted in the middle.
function arcPath(a: Vec, b: Vec, lift: number, steps = 20): Vec[] {
  return Array.from({ length: steps + 1 }, (_, index) => {
    const t = index / steps;
    return [
      lerp(a[0], b[0], t),
      lerp(a[1], b[1], t) + lift * 4 * t * (1 - t),
      lerp(a[2], b[2], t),
    ];
  });
}

const MESH_VS = `#version 300 es
layout(location=0) in vec3 aPos; layout(location=1) in vec3 aNor;
uniform mat4 uVP, uM; out vec3 vN; out vec3 vW;
void main(){ vec4 w=uM*vec4(aPos,1.); vW=w.xyz; vN=mat3(uM)*aNor; gl_Position=uVP*w; }`;
const MESH_FS = `#version 300 es
precision highp float;
in vec3 vN; in vec3 vW;
uniform vec3 uColor, uLight, uEye, uPaper, uGridInk, uFocus; uniform float uEmis, uAlpha, uGrid, uFade;
out vec4 o;
void main(){
  vec3 n=normalize(vN), v=normalize(uEye-vW);
  if(dot(n,v)<0.) n=-n;
  float hemisphere=mix(.48,.88,clamp(n.y*.5+.5,0.,1.));
  float key=max(dot(n,uLight),0.)*.28;
  vec3 c=uColor*mix(hemisphere+key,1.,uEmis);
  c+=pow(1.-max(dot(n,v),0.),3.)*.16*uColor;
  c+=pow(max(dot(reflect(-uLight,n),v),0.),28.)*.12*(1.-uEmis);
  if(uGrid>0.){
    vec2 g=vW.xz, f=fwidth(g);
    vec2 a=abs(fract(g/2.-.5)-.5)/(f/2.), b=abs(fract(g/10.-.5)-.5)/(f/10.);
    float minor=(1.-min(min(a.x,a.y),1.))*clamp(1.-max(f.x,f.y)*1.1,0.,1.);
    float major=1.-min(min(b.x,b.y),1.);
    c=mix(uColor,uGridInk,max(minor*.3,major*.62));
    c*=1.-.16*(1.-smoothstep(0.,2.8,length(g-uFocus.xz)));
    c=mix(c,uPaper,smoothstep(.5,1.,length(g-uFocus.xz)/uFade));
  }
  o=vec4(c,uAlpha);
}`;
const LINE_VS = `#version 300 es
layout(location=0) in vec3 aPos; layout(location=1) in float aRun;
uniform mat4 uVP, uM; out float vRun;
void main(){ gl_Position=uVP*uM*vec4(aPos,1.); gl_Position.z-=.0004*gl_Position.w; vRun=aRun; }`;
const LINE_FS = `#version 300 es
precision highp float;
in float vRun; uniform vec3 uColor; uniform float uAlpha, uDash; out vec4 o;
void main(){ if(uDash>0. && fract(vRun/uDash)>.55) discard; o=vec4(uColor,uAlpha); }`;
const POINT_VS = `#version 300 es
layout(location=0) in vec3 aPos; layout(location=1) in float aSize; layout(location=2) in vec4 aCol;
uniform mat4 uVP; uniform float uPx; out vec4 vCol;
void main(){ gl_Position=uVP*vec4(aPos,1.); gl_PointSize=clamp(aSize*uPx/gl_Position.w,2.,96.); vCol=aCol; }`;
const POINT_FS = `#version 300 es
precision highp float;
in vec4 vCol; out vec4 o;
void main(){ float r=length(gl_PointCoord-.5)*2.; if(r>1.) discard;
  o=vec4(vCol.rgb,(pow(1.-r,2.2)*.7+smoothstep(.46,.2,r))*vCol.a); }`;

const PALETTE = [
  "paper",
  "grid",
  "plinth",
  "steel",
  "fin",
  "dial",
  "brass",
  "copper",
  "ink",
  "glass",
  "loop",
  "trace",
  "raw",
  "ssh",
  "control",
  "egress",
  "good",
  "warn",
  "bad",
  "off",
  "muted",
  "card",
  "edge",
];
const LAYERS: LayerName[] = ["boundaries", "ssh", "trace", "quota", "alerts"];
const PAD = [14, 10];
const PIPE_Y = 1.15;
const LABEL_REACH = 44;

interface FloorState {
  gl: WebGL2RenderingContext | null;
  ink: CanvasRenderingContext2D;
  glCanvas: HTMLCanvasElement;
  inkCanvas: HTMLCanvasElement;
  w: number;
  h: number;
  dpr: number;
  programs: Record<string, Program>;
  cache: Map<string, Mesh>;
  parts: Part[];
  picks: Pick[];
  labels: Label[];
  flows: Flow[];
  glows: Glow[];
  ticks: ((dt: number) => void)[];
  hosts: Map<string, HostState>;
  manifolds: Map<string, ManifoldState>;
  links: Map<string, { link: FloorLink }>;
  providers: { view: ProviderView; level: number }[];
  sig: string;
  model: FloorModel | null;
  layers: Record<string, boolean>;
  active: boolean;
  hover: Pick | null;
  selected: Pick | null;
  focus: string | null;
  bounds: number[];
  centre: Vec;
  extent: Vec[];
  /** Corners of the provider shelf, framed only while its layer is on. */
  shelf: Vec[];
  pal: Record<string, Vec>;
  css: Record<string, string>;
  dark: boolean;
  cb: FloorCallbacks;
  pointer: [number, number] | null;
  points: Float32Array;
  pointBuffer: WebGLBuffer | null;
  pointVao: WebGLVertexArrayObject | null;
  idle: number;
  skip: boolean;
  free: boolean;
  framed: boolean;
}
const CAMERA_KEYS = ["yaw", "pitch", "span", "fov", "tx", "ty", "tz"] as const;
type Orbit = Record<(typeof CAMERA_KEYS)[number], number>;

/** The fleet floor: WebGL2 geometry under a 2D ink overlay, on the two given canvases. */
export function createFloorStage(
  glCanvas: HTMLCanvasElement,
  inkCanvas: HTMLCanvasElement,
  callbacks: FloorCallbacks = {},
) {
  const S: FloorState = {
    gl: null,
    ink: inkCanvas.getContext("2d") as CanvasRenderingContext2D,
    glCanvas,
    inkCanvas,
    w: 1,
    h: 1,
    dpr: 1,
    programs: {},
    cache: new Map(),
    parts: [],
    picks: [],
    labels: [],
    flows: [],
    glows: [],
    ticks: [],
    hosts: new Map(),
    manifolds: new Map(),
    links: new Map(),
    providers: [],
    sig: "",
    model: null,
    layers: Object.fromEntries(LAYERS.map((name) => [name, true])),
    active: false,
    hover: null,
    selected: null,
    focus: null,
    bounds: [-10, 10, -10, 10],
    centre: [0, 1, 0],
    extent: [],
    shelf: [],
    pal: {},
    css: {},
    dark: false,
    cb: callbacks,
    pointer: null,
    points: new Float32Array(1024 * 8),
    pointBuffer: null,
    pointVao: null,
    idle: 0,
    skip: false,
    free: false,
    framed: false,
  };
  const cam = {
    yaw: 0.62,
    pitch: 0.6,
    span: 26,
    fov: 0.62,
    tx: 0,
    ty: 1,
    tz: 0,
    iso: false,
    aspect: 1,
    goal: {
      yaw: 0.62,
      pitch: 0.6,
      span: 26,
      fov: 0.62,
      tx: 0,
      ty: 1,
      tz: 0,
    } as Orbit,
    vp: new Float32Array(16),
    view: new Float32Array(16),
    proj: new Float32Array(16),
    eye: [0, 0, 0] as Vec,
    right: [1, 0, 0] as Vec,
    up: [0, 1, 0] as Vec,
    forward: [0, 0, -1] as Vec,
  };
  const disposers: (() => void)[] = [];
  const light = vUnit([-0.45, 0.82, 0.38]);

  function readPalette() {
    const style = getComputedStyle(document.documentElement);
    S.dark = document.documentElement.dataset.theme === "dark";
    for (const key of PALETTE) {
      const text = style.getPropertyValue(`--gl-${key}`).trim() || "#888888";
      const value = Number.parseInt(text.slice(1), 16);
      S.css[key] = text;
      S.pal[key] = [
        ((value >> 16) & 255) / 255,
        ((value >> 8) & 255) / 255,
        (value & 255) / 255,
      ];
    }
  }

  function program(vertex: string, fragment: string): Program {
    const gl = S.gl as WebGL2RenderingContext;
    const build = (type: number, source: string) => {
      const shader = gl.createShader(type) as WebGLShader;
      gl.shaderSource(shader, source);
      gl.compileShader(shader);
      return shader;
    };
    const linked = gl.createProgram();
    gl.attachShader(linked, build(gl.VERTEX_SHADER, vertex));
    gl.attachShader(linked, build(gl.FRAGMENT_SHADER, fragment));
    gl.linkProgram(linked);
    if (!gl.getProgramParameter(linked, gl.LINK_STATUS))
      throw new Error("shader link failed");
    const uniforms: Program["uniforms"] = {};
    for (
      let index = 0;
      index < gl.getProgramParameter(linked, gl.ACTIVE_UNIFORMS);
      index += 1
    ) {
      const name = gl.getActiveUniform(linked, index)?.name ?? "";
      uniforms[name] = gl.getUniformLocation(linked, name);
    }
    return { linked, uniforms };
  }

  function setupGl() {
    const gl = S.glCanvas.getContext("webgl2", {
      antialias: true,
      alpha: false,
      powerPreference: "low-power",
    });
    if (!gl) return;
    S.gl = gl;
    try {
      S.programs = {
        mesh: program(MESH_VS, MESH_FS),
        line: program(LINE_VS, LINE_FS),
        point: program(POINT_VS, POINT_FS),
      };
    } catch {
      S.gl = null;
      return;
    }
    S.pointVao = gl.createVertexArray();
    S.pointBuffer = gl.createBuffer();
    gl.bindVertexArray(S.pointVao);
    gl.bindBuffer(gl.ARRAY_BUFFER, S.pointBuffer);
    gl.bufferData(gl.ARRAY_BUFFER, S.points.byteLength, gl.DYNAMIC_DRAW);
    for (const [slot, size, offset] of [
      [0, 3, 0],
      [1, 1, 12],
      [2, 4, 16],
    ]) {
      gl.enableVertexAttribArray(slot);
      gl.vertexAttribPointer(slot, size, gl.FLOAT, false, 32, offset);
    }
    gl.bindVertexArray(null);
  }

  // Upload a geometry once and share it between every part of the same shape.
  function mesh(key: string, build: () => Geo): Mesh {
    let entry = S.cache.get(key);
    if (entry) return entry;
    const g = build();
    entry = {
      edges: new Float32Array(g.e),
      count: g.v.length / 6,
      lineCount: g.e.length / 4,
    };
    const { gl } = S;
    if (gl) {
      const upload = (data: number[], layout: number[][], stride: number) => {
        const vao = gl.createVertexArray();
        gl.bindVertexArray(vao);
        gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());
        gl.bufferData(gl.ARRAY_BUFFER, new Float32Array(data), gl.STATIC_DRAW);
        layout.forEach(([size, offset], slot) => {
          gl.enableVertexAttribArray(slot);
          gl.vertexAttribPointer(slot, size, gl.FLOAT, false, stride, offset);
        });
        return vao;
      };
      if (entry.count)
        entry.vao = upload(
          g.v,
          [
            [3, 0],
            [3, 12],
          ],
          24,
        );
      if (entry.lineCount)
        entry.lineVao = upload(
          g.e,
          [
            [3, 0],
            [1, 12],
          ],
          16,
        );
    }
    S.cache.set(key, entry);
    return entry;
  }

  const value = <T>(spec: Spec<T>): T =>
    typeof spec === "function" ? (spec as () => T)() : spec;

  // Register one drawable. Colours are palette keys, so a theme change needs
  // no rebuild. `tick` moves the part, and `alpha` below 1 makes it glass.
  function part(
    shape: Mesh,
    matrix: Float32Array,
    color: Spec<string>,
    options: PartOptions = {},
  ): Part {
    const entry: Part = {
      mesh: shape,
      m: matrix,
      color,
      emis: 0,
      alpha: 1,
      edge: "edge",
      layer: null,
      a: 1,
      ...options,
    };
    S.parts.push(entry);
    return entry;
  }
  const box = (w: number, h: number, d: number, c = 0) =>
    mesh(`box:${w}:${h}:${d}:${c}`, () => gBox(w, h, d, c));
  const drum = (radius: number, height: number, sides = 20) =>
    mesh(`drum:${radius}:${height}:${sides}`, () =>
      gPrism(ring(sides, radius), height),
    );
  const torus = (major: number, minor: number) =>
    mesh(`torus:${major}:${minor}`, () => gTorus(major, minor));
  const gear = (teeth: number, module: number, thick: number) =>
    mesh(`gear:${teeth}:${module}:${thick}`, () =>
      gPrism(gearOutline(teeth, module), thick),
    );

  function flow(type: string, path: Vec[], options: Partial<Flow> = {}): Flow {
    const run = [0];
    for (let index = 1; index < path.length; index += 1) {
      run.push(
        run[index - 1] + Math.hypot(...vSub(path[index], path[index - 1])),
      );
    }
    const entry: Flow = {
      type,
      path,
      run,
      total: run[run.length - 1],
      beads: 4,
      speed: 3.2,
      valve: -1,
      live: () => true,
      redacted: () => true,
      ...options,
    };
    S.flows.push(entry);
    return entry;
  }

  function along(entry: Flow, distance: number) {
    const { path, run, total } = entry;
    const at = ((distance % total) + total) % total;
    let index = 1;
    while (index < run.length - 1 && run[index] < at) index += 1;
    const t = (at - run[index - 1]) / (run[index] - run[index - 1] || 1);
    return [0, 1, 2].map((axis) =>
      lerp(path[index - 1][axis], path[index][axis], t),
    );
  }

  function pipe(
    type: Spec<string>,
    path: Vec[],
    radius: number,
    options: PartOptions = {},
  ) {
    const key = `tube:${S.cache.size}`;
    return part(
      mesh(key, () => gTube(path, radius)),
      mTRS(0, 0, 0),
      type,
      { edge: type, emis: 0.25, ...options },
    );
  }

  // One host engine bay, built around the pad centre (ox, oz).
  function buildHost(state: HostState, ox: number, oz: number) {
    const view = () => state.view;
    const host = state.id;
    const ghost = () => (view().offline ? 0.3 : 1);
    // Green means healthy only, so a warning outranks a plain "online".
    const mood = () =>
      view().tone === "good" ? view().outline || "good" : view().tone;
    const lamp = () =>
      view().offline || view().tone === "pending" ? "off" : mood();
    const solid = (
      shape: Mesh,
      x: number,
      y: number,
      z: number,
      color: Spec<string>,
      options: PartOptions = {},
    ) =>
      part(
        shape,
        mTRS(ox + x, y, oz + z, options.rx, options.ry, options.rz),
        color,
        { host, alpha: ghost, ...options },
      );
    const P = (x: number, y: number, z: number): Vec => [ox + x, y, oz + z];

    solid(box(PAD[0], 0.4, PAD[1], 0.12), 0, 0, 0, "plinth", {
      edge: () =>
        view().red ? "bad" : view().outline === "warn" ? "warn" : "edge",
    });
    const profile = view().profile;
    if (profile === "laptop") {
      solid(box(5.8, 0.28, 3.7, 0.2), -3.2, 0.42, -1.8, "steel");
      solid(box(5.6, 2.7, 0.18, 0.12), -3.2, 0.6, -3.45, "fin", { rx: -0.18 });
      solid(box(5.1, 2.2, 0.04, 0.06), -3.2, 0.75, -3.31, "glass", {
        rx: -0.18,
        emis: 0.12,
      });
    } else if (profile === "station") {
      solid(box(6.2, 0.85, 3.8, 0.28), -3.2, 0.42, -1.8, "steel");
      solid(box(5.7, 0.08, 3.3, 0.06), -3.2, 1.29, -1.8, "fin");
    } else {
      solid(box(3.3, 3.9, 3.5, 0.25), -3.2, 0.4, -1.8, "steel");
      for (let fin = 0; fin < 7; fin += 1)
        solid(box(0.14, 3.1, 2.9), -4.6 + fin * 0.46, 0.8, -1.8, "fin", {
          edge: null,
        });
    }
    solid(drum(0.2, 0.26, 12), -0.85, 2.8, -0.4, lamp, { emis: 1 });
    S.glows.push({
      at: P(-0.85, 3.2, -0.4),
      size: 1.5,
      color: lamp,
      host,
      pulse: () => (view().red ? 5 : 1.4),
      show: () => !view().offline && view().tone !== "pending",
    });

    // Instrument fascia: a wedge in front of the block that carries the dials.
    const fascia = mesh("fascia", () => {
      const g = geo();
      const profile = [
        [0, 0],
        [1.5, 0],
        [1.5, 0.2],
        [0, 1.4],
      ];
      const side = (x: number) => profile.map(([z, y]) => [x, y, z]);
      const left = side(-2.8),
        right = side(2.8);
      for (let index = 0; index < 4; index += 1) {
        const next = (index + 1) % 4;
        g.quad(left[index], left[next], right[next], right[index]);
        g.line(left[index], right[index]);
        g.line(left[index], left[next]);
        g.line(right[index], right[next]);
      }
      g.quad(left[0], left[1], left[2], left[3]);
      g.quad(right[0], right[1], right[2], right[3]);
      return g;
    });
    solid(fascia, -3.2, 0.4, 0, "steel");
    // Dials lie in the plane of the fascia. Each needle turns about the dial
    // normal first, then leans back with the slope.
    const lean = -Math.atan2(1.5, 1.2);
    const upright = ([x, y, z]: Vec) => [x, -z, y];
    const face = mesh("dial-face", () =>
      gPrism(ring(24, 0.6), 0.05).map(upright),
    );
    const bezel = mesh("dial-bezel", () =>
      gTorus(0.6, 0.06, 24, 6).map(upright),
    );
    const zone = mesh("dial-zone", () => {
      // The red arc marks the last fifth of the sweep, next to the limit.
      const sweep = Array.from(
        { length: 7 },
        (_, step) =>
          Math.PI / 2 + (0.5 - (0.8 + (step * 0.2) / 6)) * ((TAU * 2) / 3),
      );
      const g = geo();
      for (let step = 0; step < 6; step += 1) {
        const [a, b] = [sweep[step], sweep[step + 1]];
        g.quad(
          [0.36 * Math.cos(a), 0.36 * Math.sin(a), 0.06],
          [0.5 * Math.cos(a), 0.5 * Math.sin(a), 0.06],
          [0.5 * Math.cos(b), 0.5 * Math.sin(b), 0.06],
          [0.36 * Math.cos(b), 0.36 * Math.sin(b), 0.06],
        );
      }
      return g;
    });
    const needle = mesh("dial-needle", () => {
      const g = geo();
      g.quad(
        [-0.035, -0.1, 0.09],
        [0.035, -0.1, 0.09],
        [0.012, 0.46, 0.09],
        [-0.012, 0.46, 0.09],
      );
      return g;
    });
    ["ram", "swap", "disk"].forEach((name, index) => {
      const x = -5.15 + index * 1.5;
      const centre = [x, 1.2, 0.75];
      const options = { rx: lean };
      const [cx, cy, cz] = centre;
      solid(face, cx, cy, cz, "dial", options);
      solid(bezel, cx, cy, cz, "brass", options);
      solid(zone, cx, cy, cz, "bad", { ...options, emis: 0.7, edge: null });
      const hand = solid(
        needle,
        cx,
        cy,
        cz,
        () => (view().gauges?.[name]?.tone === "bad" ? "bad" : "ink"),
        { ...options, emis: 1, edge: null },
      );
      // The needle sweeps 240 degrees, from lower left to lower right.
      hand.tick = () =>
        mTRS(
          ox + centre[0],
          centre[1],
          oz + centre[2],
          lean,
          0,
          (0.5 - state.needles[index]) * ((TAU * 2) / 3),
          1,
          1,
          1,
          hand.m,
        );
      S.labels.push({
        kind: "tag",
        host,
        at: P(x, 1.3, 0.8),
        text: () => view().gauges?.[name]?.text ?? "",
        urgent: () =>
          ["warn", "bad"].includes(view().gauges?.[name]?.tone ?? ""),
        dx: [-70, -40, 0][index],
        dy: [-40, -75, -105][index],
      });
    });
    // Six pegs show live occupancy. A lit peg is one active agent process, and
    // the pegs turn amber when the count passes the declared worker slots.
    for (let slot = 0; slot < 6; slot += 1) {
      const x = -1.35 + (slot % 3) * 0.32,
        z = 0.4 + Math.floor(slot / 3) * 0.45;
      const lit = () => !view().offline && slot < (view().workers.active ?? 0);
      const over = () => (view().workers.active ?? 0) > view().workers.max;
      solid(
        drum(0.11, 0.14, 10),
        x,
        0.4 + 1.4 - z * 0.8 - 0.05,
        z,
        () =>
          !lit()
            ? "off"
            : view().workers.open === false
              ? "bad"
              : over()
                ? "warn"
                : "good",
        { rx: lean + Math.PI / 2, emis: () => (lit() ? 1 : 0.2), edge: null },
      );
    }
    S.labels.push({
      kind: "tag",
      host,
      at: P(-1.05, 1.1, 0.7),
      text: () => view().workers.text,
      dx: 60,
      dy: -62,
    });

    // Flywheel: an involute pair whose speed follows the host's load.
    const toward = -Math.PI / 6;
    const span = (0.15 * (18 + 9)) / 2;
    const second = [
      1.4 + span * Math.cos(toward),
      -2.2 + span * Math.sin(toward),
    ];
    for (const [x, z, radius] of [
      [1.4, -2.2, 0.32],
      [second[0], second[1], 0.24],
    ])
      solid(drum(radius, 0.42, 12), x, 0.4, z, "fin");
    const wheel = solid(gear(18, 0.15, 0.26), 1.4, 0.82, -2.2, "brass");
    const pinion = solid(
      gear(9, 0.15, 0.26),
      second[0],
      0.82,
      second[1],
      "copper",
    );
    wheel.tick = () =>
      mTRS(ox + 1.4, 0.82, oz - 2.2, 0, -state.spin, 0, 1, 1, 1, wheel.m);
    pinion.tick = () =>
      mTRS(
        ox + second[0],
        0.82,
        oz + second[1],
        0,
        -meshAngle(state.spin, 18, 9, toward),
        0,
        1,
        1,
        1,
        pinion.m,
      );
    solid(drum(0.2, 0.1, 10), 1.4, 1.08, -2.2, "fin");
    solid(drum(0.14, 0.1, 10), second[0], 1.08, second[1], "fin");
    S.labels.push({
      kind: "tag",
      host,
      at: P(1.4, 1.2, -2.2),
      text: () => view().load?.text ?? "",
      dx: 44,
      dy: -58,
    });

    // Disk reserve bar along the front edge. It fills towards the RED limit.
    solid(box(10, 0.06, 0.24), 0, 0.4, 4.7, "fin", { edge: null });
    const bar = mesh("bar", () =>
      gBox(1, 0.1, 0.2).map(([x, y, z], normal) =>
        normal ? [x, y, z] : [x + 0.5, y, z],
      ),
    );
    const reserve = solid(
      bar,
      -5,
      0.4,
      4.7,
      () => view().gauges?.disk?.tone ?? "off",
      { emis: 0.8, edge: null },
    );
    reserve.tick = () =>
      mTRS(
        ox - 5,
        0.4,
        oz + 4.7,
        0,
        0,
        0,
        Math.max(0.02, 10 * state.needles[2]),
        1,
        1,
        reserve.m,
      );
    // CPU load bar along the back edge. A full bar is one runnable task per core.
    solid(box(10, 0.06, 0.24), 0, 0.4, -4.7, "fin", { edge: null });
    const load = solid(bar, -5, 0.4, -4.7, () => view().load?.tone ?? "off", {
      emis: 0.8,
      edge: null,
    });
    load.tick = () =>
      mTRS(
        ox - 5,
        0.4,
        oz - 4.7,
        0,
        0,
        0,
        Math.max(0.02, 10 * state.load),
        1,
        1,
        load.m,
      );

    // Loopback zone: harness cartridges on a rail that leaves through the valve.
    const hasTrace = view().trace !== "none";
    view().harnesses.forEach((harness, index) => {
      const x = -5.9 + index * 1.25;
      if (index > 3) return;
      solid(
        box(0.85, 1.2, 1, 0.1),
        x,
        0.4,
        3.1,
        harness.present ? "copper" : "plinth",
        harness.present ? {} : { alpha: 0.25 },
      );
      S.labels.push({
        kind: "tag",
        host,
        at: P(x, 1.65, 3.1),
        text: () => harness.label,
        dx: -48 - index * 38,
        dy: 26 - index * 2,
      });
    });
    const loop = mesh("loop", () =>
      gPrism(
        ring(40, 1).map(([x, z]) => [x * 3.45, z * 1.55]),
        1.9,
        0,
        true,
      ),
    );
    part(loop, mTRS(ox - 2.95, 0.4, oz + 3.1), "loop", {
      host,
      alpha: 0.12,
      layer: "boundaries",
      dash: 0.5,
      edge: "loop",
    });
    S.labels.push({
      kind: "tag",
      host,
      layer: "boundaries",
      at: P(-5.4, 2.3, 4.1),
      text: () => view().words.loopback,
      dx: -54,
      dy: -16,
    });
    if (hasTrace) {
      const rail = [
        P(-6.3, PIPE_Y, 3.1),
        P(0.5, PIPE_Y, 3.1),
        P(2.2, PIPE_Y, 3.1),
      ];
      pipe("raw", rail.slice(0, 2), 0.1, {
        host,
        layer: "trace",
        alpha: ghost,
      });
      pipe(view().redactor ? "trace" : "raw", rail.slice(1), 0.1, {
        host,
        layer: "trace",
        alpha: ghost,
      });
      const valveAt = P(0.5, PIPE_Y, 3.1);
      const ringOptions = {
        host,
        layer: "trace",
        alpha: () => (view().redactor ? ghost() : 0.3),
      };
      part(
        torus(0.55, 0.13),
        mTRS(valveAt[0], valveAt[1], valveAt[2], 0, 0, Math.PI / 2),
        "brass",
        ringOptions,
      );
      part(
        mesh("screen", () => gPrism(ring(16, 0.46), 0.05, -0.025)),
        mTRS(valveAt[0], valveAt[1], valveAt[2], 0, 0, Math.PI / 2),
        "trace",
        { host, layer: "trace", alpha: 0.4, edge: "trace" },
      );
      solid(box(0.5, PIPE_Y - 1.08, 1.2), 0.5, 0.4, 3.1, "fin", {
        layer: "trace",
      });
      S.labels.push({
        kind: "stamp",
        host,
        layer: "trace",
        at: valveAt,
        text: () => view().words.redactor,
        stamp: () => view().words.stamp,
        dx: 16,
        dy: 44,
      });
      S.picks.push({
        kind: "valve",
        id: host,
        sphere: [valveAt, 0.9],
        tip: () => view().words.valveTip,
        host,
      });
      state.rail = rail;
    }
    if (view().roles.includes("trace_store")) {
      solid(
        mesh("hex", () => gPrism(ring(6, 0.8, Math.PI / 6), 1.3)),
        3.2,
        0.4,
        3.1,
        "steel",
      );
      for (const level of [0, 0.54, 1.08])
        solid(drum(0.85, 0.42), 5.3, 0.4 + level, 3.1, "trace", { emis: 0.2 });
      pipe("trace", [P(2.2, PIPE_Y, 3.1), P(2.5, PIPE_Y, 3.1)], 0.1, {
        host,
        layer: "trace",
      });
      pipe("trace", [P(3.9, PIPE_Y, 3.1), P(4.5, PIPE_Y, 3.1)], 0.1, {
        host,
        layer: "trace",
      });
      S.labels.push(
        {
          kind: "tag",
          host,
          at: P(3.2, 1.75, 3.1),
          text: () => view().words.collector,
          dx: 8,
          dy: -40,
        },
        {
          kind: "tag",
          host,
          at: P(5.3, 2, 3.1),
          text: () => view().words.store,
          dx: 30,
          dy: -22,
        },
      );
      state.ports.store = P(3.2, 2.1, 3.1);
    }
    // Uplink mast: every host reaches the control plane through it.
    solid(drum(0.07, 1.7, 8), 5.9, 0.4, -4.1, "fin");
    state.ports.mast = P(5.9, 2.15, -4.1);
    if (view().roles.includes("control_plane")) {
      solid(box(2.3, 1.5, 1.7, 0.2), 4.3, 0.4, -0.7, "control", { emis: 0.15 });
      solid(drum(0.09, 1.5, 8), 4.3, 1.9, -0.7, "fin");
      state.ports.mast = P(4.3, 3.45, -0.7);
      S.labels.push({
        kind: "tag",
        host,
        at: P(4.3, 2, -0.7),
        text: () => view().words.control,
        dx: 40,
        dy: -30,
      });
    }
    S.glows.push({
      at: state.ports.mast,
      size: 1.1,
      color: "control",
      layer: "ssh",
      host,
      pulse: () => 2.2,
      show: () => !view().offline,
    });
    view()
      .capabilities.slice(0, 10)
      .forEach((_, index) =>
        solid(drum(0.12, 0.2, 8), 6.4, 0.4, -2.9 + index * 0.42, "brass", {
          edge: null,
        }),
      );
    if (view().capabilities.length) {
      S.labels.push({
        kind: "tag",
        host,
        at: P(6.4, 0.7, -2.2),
        text: () => view().words.capabilities,
        dx: -8,
        dy: -44,
      });
    }
    S.labels.push({
      kind: "plate",
      host,
      at: P(0, 0, PAD[1] / 2 + 1.1),
      title: () => view().title,
      lines: () => view().plate,
      dot: mood,
      badge: () => view().badge,
    });
    S.picks.push({
      kind: "host",
      id: host,
      box: [P(-7, 0, -5), P(7, 3.4, 5)],
      tip: () => view().tip,
      host,
    });
    S.ticks.push((dt) => {
      const current = view();
      const ease = dt ? 1 - Math.exp(-dt * 5) : 1;
      ["ram", "swap", "disk"].forEach((name, index) => {
        state.needles[index] +=
          (clamp(current.gauges?.[name]?.ratio) - state.needles[index]) * ease;
      });
      state.load += (clamp(current.load?.ratio) - state.load) * ease;
      // The flywheel turns with the measured CPU load of the host.
      state.spin +=
        dt * (current.offline || current.red ? 0 : 0.3 + 2.2 * state.load);
    });
  }

  function portToward(
    from: HostState,
    to: HostState,
    height: number,
    shift: number,
  ): Vec {
    const dx = to.x - from.x,
      dz = to.z - from.z;
    return Math.abs(dx) >= Math.abs(dz)
      ? [from.x + (Math.sign(dx) * PAD[0]) / 2, height, from.z + shift]
      : [from.x + shift, height, from.z + (Math.sign(dz) * PAD[1]) / 2];
  }

  function buildManifold(entry: ManifoldState, x: number, z: number) {
    const tone = () =>
      entry.view.tone === "bad"
        ? "bad"
        : entry.view.tone === "warn"
          ? "warn"
          : entry.kind;
    const options: PartOptions = { layer: entry.layer };
    part(box(1.3, 2.2, 1.3, 0.12), mTRS(x, 0, z), "steel", options);
    part(
      mesh("flange", () => gPrism(ring(6, 1.3, Math.PI / 6), 0.5)),
      mTRS(x, 2.2, z),
      "brass",
      options,
    );
    part(
      mesh("crown", () => gPrism(ring(6, 0.8, Math.PI / 6), 0.36)),
      mTRS(x, 2.7, z),
      "steel",
      options,
    );
    part(torus(1, 0.09), mTRS(x, 2.96, z), tone, {
      ...options,
      emis: 1,
      edge: null,
    });
    S.glows.push({
      at: [x, 3.2, z],
      size: 2.6,
      color: tone,
      layer: entry.layer,
      pulse: () => 1.6,
    });
    S.labels.push({
      kind: "plate",
      small: true,
      id: entry.kind,
      urgent: () => ["warn", "bad"].includes(entry.view.tone),
      layer: entry.layer,
      at: [x, 4.3, z],
      title: () => entry.view.title,
      lines: () => entry.view.plate,
    });
    S.picks.push({
      kind: "manifold",
      id: entry.kind,
      sphere: [[x, 2.6, z], 1.5],
      tip: () => entry.view.tip,
      layer: entry.layer,
    });
    entry.port = [x, 3, z];
    S.extent.push([x, 5.2, z]);
  }

  function linkKey(link: FloorLink) {
    return `${link.type}:${link.from}>${link.to}`;
  }

  function buildScene() {
    const gl = S.gl;
    if (gl) {
      for (const entry of S.cache.values()) {
        gl.deleteVertexArray(entry.vao ?? null);
        gl.deleteVertexArray(entry.lineVao ?? null);
      }
    }
    S.cache.clear();
    Object.assign(S, {
      parts: [],
      picks: [],
      labels: [],
      flows: [],
      glows: [],
      ticks: [],
      providers: [],
    });
    const model = S.model as FloorModel;
    const count = model.hosts.length;
    const columns = count <= 3 ? count : Math.ceil(count / 2);
    const rows = Math.ceil(count / columns);
    const halfWidth = (columns * 19) / 2 + 2.5;
    const back = -((rows * 15.5) / 2 + 4);
    const front = (rows * 15.5) / 2 + 2.5;
    const previous = S.hosts;
    S.hosts = new Map();
    model.hosts.forEach((view, index) => {
      const x = ((index % columns) - (columns - 1) / 2) * 19;
      const z = ((rows - 1) / 2 - Math.floor(index / columns)) * 15.5 + 1;
      const old = previous.get(view.id);
      S.hosts.set(view.id, {
        id: view.id,
        view,
        x,
        z,
        ports: {},
        needles: old?.needles ?? [0, 0, 0],
        load: old?.load ?? 0,
        spin: old?.spin ?? index,
      });
    });
    const outside = halfWidth + 7;
    const providers = model.providers.slice(0, 10);
    const edgeRows = Math.min(5, providers.length + (model.github ? 1 : 0));
    S.bounds = [
      -halfWidth - 1,
      providers.length || model.github ? outside + 5 : halfWidth + 1,
      back - 1,
      front + 1,
    ];
    const [left, right, far, near] = S.bounds;
    S.centre = [(left + right) / 2, 1, (far + near) / 2];
    S.shelf = [];
    // The camera frames these points, which hug the drawn shapes.
    S.extent = [0, 4.2].flatMap((y) => [
      [-halfWidth, y, back],
      [halfWidth, y, back],
      [halfWidth, y, front + 1.5],
      [-halfWidth, y, front + 1.5],
    ]);

    part(
      mesh("floor", () => {
        const g = geo();
        g.quad([-400, 0, -400], [400, 0, -400], [400, 0, 400], [-400, 0, 400]);
        return g;
      }),
      mTRS(0, -0.03, 0),
      "paper",
      { grid: 1, edge: null },
    );
    for (const state of S.hosts.values()) buildHost(state, state.x, state.z);

    // Private tailnet bulkhead: a glass cage with a dashed rim.
    const cage = mesh("cage", () =>
      gPrism(
        [
          [-halfWidth, back],
          [halfWidth, back],
          [halfWidth, front],
          [-halfWidth, front],
        ],
        4.2,
        0,
        true,
      ),
    );
    part(cage, mTRS(0, 0, 0), "glass", {
      alpha: 0.07,
      layer: "boundaries",
      dash: 0.9,
      edge: "glass",
    });
    S.labels.push({
      kind: "zone",
      layer: "boundaries",
      at: [-halfWidth + 0.6, 0, front + 0.9],
      text: () => model.words.tailnet,
    });

    const manifolds = new Map<string, ManifoldState>();
    const slots = model.manifolds.length;
    model.manifolds.forEach((view, index) => {
      const entry: ManifoldState = {
        kind: view.kind,
        view,
        layer: view.kind === "trace" ? "trace" : "ssh",
        port: [0, 0, 0],
      };
      buildManifold(
        entry,
        (index - (slots - 1) / 2) * Math.min(12, halfWidth),
        back,
      );
      manifolds.set(view.kind, entry);
    });
    S.manifolds = manifolds;

    // External API edge: provider fuel tubes outside the bulkhead.
    if (providers.length || model.github) {
      const length = edgeRows * 2.2 + 1.6;
      S.shelf.push(
        ...[0, 3.4].flatMap((y) =>
          [-1, 1].map((side) => [outside + 4.2, y, side * (length / 2 + 1.2)]),
        ),
      );
      part(box(6, 0.3, length, 0.1), mTRS(outside, 0, 0), "plinth", {
        layer: "boundaries",
      });
      const border = mesh("edge-zone", () =>
        gPrism(
          [
            [-4.2, -length / 2 - 1.2],
            [4.2, -length / 2 - 1.2],
            [4.2, length / 2 + 1.2],
            [-4.2, length / 2 + 1.2],
          ],
          0.02,
          0,
          true,
        ),
      );
      part(border, mTRS(outside, 0, 0), "egress", {
        alpha: 0.5,
        layer: "boundaries",
        dash: 0.6,
        edge: "egress",
      });
      S.labels.push({
        kind: "zone",
        layer: "boundaries",
        at: [outside - 4, 0, length / 2 + 2.1],
        text: () => model.words.external,
      });
      const seat = (index: number) => [
        outside - 1.3 + Math.floor(index / 5) * 2.6,
        0.3,
        ((index % 5) - (edgeRows - 1) / 2) * 2.2,
      ];
      S.providers = providers.map((view, index) => {
        const entry = { view, level: 0 };
        const [x, y, z] = seat(index);
        const tone = () => entry.view.tone || "muted";
        const options: PartOptions = { layer: "quota" };
        part(drum(0.62, 0.12, 16), mTRS(x, y, z), "brass", options);
        part(drum(0.55, 2.4, 16), mTRS(x, y + 0.12, z), "glass", {
          ...options,
          alpha: 0.16,
        });
        const fill = part(drum(0.46, 1, 16), mTRS(x, y + 0.12, z), tone, {
          ...options,
          emis: 0.6,
          edge: null,
          alpha: () => (entry.view.percent == null ? 0.45 : 1),
        });
        fill.tick = (dt: number) => {
          entry.level +=
            (clamp(entry.view.level) - entry.level) *
            (dt ? 1 - Math.exp(-dt * 4) : 1);
          mTRS(
            x,
            y + 0.12,
            z,
            0,
            0,
            0,
            1,
            Math.max(0.02, 2.4 * entry.level),
            1,
            fill.m,
          );
        };
        if (view.locked)
          part(torus(0.7, 0.1), mTRS(x, y + 1.3, z), "bad", {
            ...options,
            emis: 1,
            edge: null,
          });
        S.labels.push({
          kind: "callout",
          layer: "quota",
          at: [x, y + 2.6, z],
          title: () => entry.view.label,
          note: () => entry.view.plate[0],
          dx: 40 + index * 12,
          dy: -30 + index * 4,
        });
        S.picks.push({
          kind: "provider",
          id: view.id,
          sphere: [[x, y + 1.3, z], 1.1],
          tip: () => entry.view.tip,
          layer: "quota",
        });
        return entry;
      });
      if (model.github) {
        const [x, y, z] = seat(providers.length);
        part(box(1.5, 1.1, 1.5, 0.15), mTRS(x, y, z), "steel", {
          layer: "quota",
        });
        S.labels.push({
          kind: "callout",
          layer: "quota",
          at: [x, y + 1.2, z],
          title: () => model.github?.label ?? "",
          note: () => model.github?.plate[0] ?? ["", ""],
          dx: 40 + providers.length * 12,
          dy: -30 + providers.length * 4,
        });
        S.picks.push({
          kind: "github",
          id: "github",
          sphere: [[x, y + 0.6, z], 1.1],
          tip: () => model.github?.tip ?? [],
          layer: "quota",
        });
      }
      // Egress gland on the bulkhead wall, and one trunk to the edge.
      const gland = [halfWidth, 1.1, 0];
      part(
        torus(0.5, 0.12),
        mTRS(gland[0], gland[1], gland[2], 0, 0, Math.PI / 2),
        "brass",
        { layer: "quota" },
      );
      const trunk = arcPath(gland, [outside - 3, 0.5, 0], 1.3, 12);
      pipe("egress", trunk, 0.1, { layer: "quota" });
      flow("egress", trunk, {
        layer: "quota",
        beads: 2,
        speed: 2.4,
        live: () => model.hosts.some((host) => !host.offline),
      });
      for (const state of S.hosts.values()) {
        if (!state.view.harnesses.some((harness) => harness.present)) continue;
        const start = [state.x + PAD[0] / 2, 0.7, state.z + 2.2];
        const path = arcPath(
          start,
          gland,
          1 + Math.hypot(gland[0] - start[0], gland[2] - start[2]) * 0.1,
          16,
        );
        pipe("egress", path, 0.06, {
          layer: "quota",
          host: state.id,
          alpha: () => (state.view.offline ? 0.25 : 1),
        });
        flow("egress", path, {
          layer: "quota",
          beads: 2,
          speed: 2.4,
          live: () => !state.view.offline,
        });
      }
    }

    S.links = new Map();
    for (const link of model.links) {
      const from = S.hosts.get(link.from),
        to = S.hosts.get(link.to);
      if (!from || !to) continue;
      const state = { link };
      S.links.set(linkKey(link), state);
      const live = () => !state.link.paused && !state.link.still;
      const tip = () => state.link.tip;
      const pick = (path: Vec[]) =>
        S.picks.push({
          kind: "link",
          id: linkKey(link),
          path,
          tip,
          layer: link.type === "trace" ? "trace" : "ssh",
        });
      if (link.type === "ssh") {
        const path = arcPath(
          portToward(from, to, 0.75, 1.4),
          portToward(to, from, 0.75, 1.4),
          2.4,
        );
        pipe(() => (state.link.paused ? "bad" : "ssh"), path, 0.07, {
          layer: "ssh",
        });
        flow("ssh", path, {
          layer: "ssh",
          beads: 1,
          speed: 6.5,
          streak: 5,
          live,
        });
        pick(path);
      } else if (link.type === "control") {
        const hub = manifolds.get("control");
        const paths: Vec[][] = hub
          ? [
              arcPath(from.ports.mast, hub.port, 2.2),
              arcPath(hub.port, to.ports.mast, 2.2),
            ]
          : [arcPath(from.ports.mast, to.ports.mast, 4.5)];
        for (const path of paths) {
          pipe("control", path, 0.045, {
            layer: "ssh",
            alpha: 0.75,
            edge: "control",
          });
          flow("control", path, {
            layer: "ssh",
            beads: 3,
            speed: 4.2,
            live: () => !from.view.offline && !to.view.offline,
          });
          pick(path);
        }
      } else {
        const hub = manifolds.get("trace");
        const start = from.rail ?? [[from.x, PIPE_Y, from.z + 3.1]];
        const exit = start[start.length - 1];
        const target = to.ports.store ?? to.ports.mast;
        const spans = hub
          ? [arcPath(exit, hub.port, 3.4), arcPath(hub.port, target, 2.8)]
          : [arcPath(exit, target, 4)];
        for (const path of spans) {
          pipe(
            () =>
              state.link.still ? "muted" : from.view.redactor ? "trace" : "raw",
            path,
            0.09,
            { layer: "trace" },
          );
          pick(path);
        }
        const raw: Vec[] = start.length > 1 ? start.slice(0, 2) : [];
        const whole = [...raw, ...spans.flat()];
        const entry = flow("trace", whole, {
          layer: "trace",
          beads: 6,
          speed: 3.4,
          live,
          redacted: () => from.view.redactor,
        });
        entry.valve = raw.length ? Math.hypot(...vSub(raw[1], raw[0])) : -1;
      }
    }
    // A trace store with local harnesses redacts and collects on its own pad.
    for (const state of S.hosts.values()) {
      if (state.view.trace === "primary" && state.rail) {
        const entry = flow("trace", state.rail, {
          layer: "trace",
          beads: 3,
          speed: 2.2,
          live: () => !state.view.offline,
          redacted: () => state.view.redactor,
        });
        entry.valve = Math.hypot(...vSub(state.rail[1], state.rail[0]));
      }
    }
    for (const alert of model.alerts) {
      const target = alert.kind === "host" ? S.hosts.get(alert.id) : null;
      const provider =
        alert.kind === "provider"
          ? S.picks.find(
              (pick) => pick.kind === "provider" && pick.id === alert.id,
            )
          : null;
      const at = target
        ? [target.x - 3.2, 5.2, target.z - 1.8]
        : provider?.sphere
          ? [provider.sphere[0][0], 4.6, provider.sphere[0][2]]
          : null;
      if (at) S.labels.push({ kind: "beacon", layer: "alerts", at, alert });
    }
  }

  function easeCamera(dt: number) {
    const ease = dt ? 1 - Math.exp(-dt * 5.5) : 1;
    let moving = false;
    for (const key of CAMERA_KEYS) {
      const gap = cam.goal[key] - cam[key];
      if (Math.abs(gap) > 0.0004) moving = true;
      cam[key] += gap * ease;
    }
    return moving;
  }

  // Derive the view and projection from the camera's current orbit. A narrow
  // field of view from far away stands in for an isometric projection.
  function placeCamera() {
    const aspect = S.w / S.h;
    const distance = cam.span / Math.tan(cam.fov / 2);
    const target = [cam.tx, cam.ty, cam.tz];
    cam.eye = [
      target[0] + distance * Math.cos(cam.pitch) * Math.sin(cam.yaw),
      target[1] + distance * Math.sin(cam.pitch),
      target[2] + distance * Math.cos(cam.pitch) * Math.cos(cam.yaw),
    ];
    const f = vUnit(vSub(target, cam.eye));
    const s = vUnit(vCross(f, [0, 1, 0]));
    const u = vCross(s, f);
    Object.assign(cam, { forward: f, right: s, up: u, aspect });
    cam.view.set([
      s[0],
      u[0],
      -f[0],
      0,
      s[1],
      u[1],
      -f[1],
      0,
      s[2],
      u[2],
      -f[2],
      0,
      -vDot(s, cam.eye),
      -vDot(u, cam.eye),
      vDot(f, cam.eye),
      1,
    ]);
    const near = Math.max(0.5, distance - 260),
      far = distance + 420;
    const scale = 1 / Math.tan(cam.fov / 2);
    cam.proj.set([
      scale / aspect,
      0,
      0,
      0,
      0,
      scale,
      0,
      0,
      0,
      0,
      (far + near) / (near - far),
      -1,
      0,
      0,
      (2 * far * near) / (near - far),
      0,
    ]);
    mMul(cam.proj, cam.view, cam.vp);
  }

  function project(p: Vec): [number, number, number] {
    const m = cam.vp;
    const w = m[3] * p[0] + m[7] * p[1] + m[11] * p[2] + m[15];
    return [
      (((m[0] * p[0] + m[4] * p[1] + m[8] * p[2] + m[12]) / w) * 0.5 + 0.5) *
        S.w,
      (0.5 - ((m[1] * p[0] + m[5] * p[1] + m[9] * p[2] + m[13]) / w) * 0.5) *
        S.h,
      w,
    ];
  }

  const shown = (entry: Shown) =>
    (!entry.layer || S.layers[entry.layer]) && (!entry.show || entry.show());

  function fillPoints(t: number) {
    const data = S.points;
    let count = 0;
    const put = (p: Vec, size: number, color: Vec, alpha: number) => {
      if (count >= 1024) return;
      data.set(
        [p[0], p[1], p[2], size, color[0], color[1], color[2], alpha],
        count * 8,
      );
      count += 1;
    };
    for (const entry of S.flows) {
      if (!shown(entry) || !entry.live()) continue;
      const head = t * entry.speed;
      for (let bead = 0; bead < entry.beads; bead += 1) {
        const distance = head + (bead * entry.total) / entry.beads;
        const local = ((distance % entry.total) + entry.total) % entry.total;
        const raw =
          entry.type === "trace" && (!entry.redacted() || local < entry.valve);
        const color = S.pal[raw ? "raw" : entry.type];
        const tail = entry.streak ?? 3;
        for (let step = 0; step < tail; step += 1) {
          if (local - step * 0.34 < 0) break;
          put(
            along(entry, distance - step * 0.34),
            0.62 - step * (0.4 / tail),
            color,
            1 - step / tail,
          );
        }
      }
    }
    for (const glow of S.glows) {
      if (!shown(glow)) continue;
      const beat = t ? 0.82 + 0.18 * Math.sin(t * glow.pulse()) : 1;
      put(
        glow.at,
        glow.size * beat,
        S.pal[value(glow.color)],
        S.dark ? 0.7 : 0.45,
      );
    }
    return count;
  }

  function drawGl(t: number) {
    const gl = S.gl as WebGL2RenderingContext;
    const { pal } = S;
    const paper = pal.paper;
    gl.viewport(0, 0, S.glCanvas.width, S.glCanvas.height);
    gl.clearColor(paper[0], paper[1], paper[2], 1);
    gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);
    gl.enable(gl.DEPTH_TEST);
    gl.disable(gl.CULL_FACE);
    const glass: Part[] = [];
    const { mesh: meshProgram, line, point } = S.programs;
    gl.useProgram(meshProgram.linked);
    let u = meshProgram.uniforms;
    gl.uniformMatrix4fv(u.uVP, false, cam.vp);
    gl.uniform3fv(u.uLight, light);
    gl.uniform3fv(u.uEye, cam.eye);
    gl.uniform3fv(u.uPaper, paper);
    gl.uniform3fv(u.uGridInk, pal.grid);
    gl.uniform3fv(u.uFocus, S.centre);
    gl.uniform1f(
      u.uFade,
      Math.max(S.bounds[1] - S.bounds[0], S.bounds[3] - S.bounds[2]) * 1.5,
    );
    const paint = (entry: Part, alpha: number) => {
      gl.uniformMatrix4fv(u.uM, false, entry.m);
      gl.uniform3fv(u.uColor, pal[value(entry.color)]);
      gl.uniform1f(u.uEmis, value(entry.emis));
      gl.uniform1f(u.uAlpha, alpha);
      gl.uniform1f(u.uGrid, entry.grid ?? 0);
      gl.bindVertexArray(entry.mesh.vao ?? null);
      gl.drawArrays(gl.TRIANGLES, 0, entry.mesh.count);
    };
    gl.disable(gl.BLEND);
    gl.depthMask(true);
    for (const entry of S.parts) {
      if (!shown(entry)) continue;
      entry.a = value(entry.alpha);
      if (entry.a < 0.999) glass.push(entry);
      else if (entry.mesh.vao) paint(entry, 1);
    }
    gl.enable(gl.BLEND);
    gl.blendFunc(gl.SRC_ALPHA, gl.ONE_MINUS_SRC_ALPHA);
    gl.depthMask(false);
    for (const entry of glass) if (entry.mesh.vao) paint(entry, entry.a);
    gl.depthMask(true);
    gl.useProgram(line.linked);
    u = line.uniforms;
    gl.uniformMatrix4fv(u.uVP, false, cam.vp);
    for (const entry of S.parts) {
      if (!entry.edge || !entry.mesh.lineVao || !shown(entry)) continue;
      gl.uniformMatrix4fv(u.uM, false, entry.m);
      gl.uniform3fv(u.uColor, pal[value(entry.edge) ?? "edge"]);
      gl.uniform1f(
        u.uAlpha,
        entry.dash ? 0.48 : Math.min(1, entry.a) * (S.dark ? 0.26 : 0.5),
      );
      gl.uniform1f(u.uDash, entry.dash ?? 0);
      gl.bindVertexArray(entry.mesh.lineVao);
      gl.drawArrays(gl.LINES, 0, entry.mesh.lineCount);
    }
    const count = fillPoints(t);
    if (count) {
      gl.useProgram(point.linked);
      gl.uniformMatrix4fv(point.uniforms.uVP, false, cam.vp);
      gl.uniform1f(
        point.uniforms.uPx,
        S.glCanvas.height / (2 * Math.tan(cam.fov / 2)),
      );
      gl.blendFunc(gl.SRC_ALPHA, S.dark ? gl.ONE : gl.ONE_MINUS_SRC_ALPHA);
      gl.depthMask(false);
      gl.bindVertexArray(S.pointVao);
      gl.bindBuffer(gl.ARRAY_BUFFER, S.pointBuffer);
      gl.bufferSubData(gl.ARRAY_BUFFER, 0, S.points, 0, count * 8);
      gl.drawArrays(gl.POINTS, 0, count);
      gl.depthMask(true);
    }
    gl.bindVertexArray(null);
  }

  // Without WebGL2 the ink layer draws every edge as a drafting wireframe.
  function drawWire(c: CanvasRenderingContext2D) {
    const p = [0, 0, 0];
    c.lineWidth = 1;
    for (const entry of S.parts) {
      if (!entry.edge || !shown(entry)) continue;
      const { edges } = entry.mesh;
      const m = entry.m;
      c.strokeStyle = S.css[value(entry.edge) ?? "edge"];
      c.globalAlpha = value(entry.alpha) < 1 ? 0.45 : 0.85;
      c.beginPath();
      for (let index = 0; index < edges.length; index += 4) {
        const [x, y, z] = [edges[index], edges[index + 1], edges[index + 2]];
        p[0] = m[0] * x + m[4] * y + m[8] * z + m[12];
        p[1] = m[1] * x + m[5] * y + m[9] * z + m[13];
        p[2] = m[2] * x + m[6] * y + m[10] * z + m[14];
        const [sx, sy, w] = project(p);
        if (w <= 0) continue;
        if (index % 8) c.lineTo(sx, sy);
        else c.moveTo(sx, sy);
      }
      c.stroke();
    }
    c.globalAlpha = 1;
  }

  function text(
    c: CanvasRenderingContext2D,
    words: string,
    x: number,
    y: number,
    color: string,
    halo = S.css.paper,
  ) {
    c.lineWidth = 3.5;
    c.strokeStyle = halo;
    c.strokeText(words, x, y);
    c.fillStyle = color;
    c.fillText(words, x, y);
  }

  const MONO = "ui-monospace, 'SF Mono', Consolas, monospace";
  const toneInk = (tone: string) =>
    S.css[["good", "warn", "bad"].includes(tone) ? tone : "muted"];

  function pickBounds(pick: Pick) {
    if (pick.sphere) {
      const [x, y, w] = project(pick.sphere[0]);
      const radius =
        (((pick.sphere[1] * S.h) / (2 * cam.span)) *
          (cam.span / Math.tan(cam.fov / 2))) /
        w;
      return [x - radius, y - radius, x + radius, y + radius];
    }
    const [low, high] = pick.box as [Vec, Vec];
    const bounds = [Infinity, Infinity, -Infinity, -Infinity];
    for (let corner = 0; corner < 8; corner += 1) {
      const [x, y] = project([
        corner & 1 ? high[0] : low[0],
        corner & 2 ? high[1] : low[1],
        corner & 4 ? high[2] : low[2],
      ]);
      bounds[0] = Math.min(bounds[0], x);
      bounds[1] = Math.min(bounds[1], y);
      bounds[2] = Math.max(bounds[2], x);
      bounds[3] = Math.max(bounds[3], y);
    }
    return bounds;
  }

  function reticle(
    c: CanvasRenderingContext2D,
    pick: Pick,
    color: string,
    width: number,
  ) {
    c.strokeStyle = color;
    c.lineWidth = width;
    c.beginPath();
    if (pick.path) {
      pick.path.forEach((point, index) => {
        const [x, y] = project(point);
        if (index) c.lineTo(x, y);
        else c.moveTo(x, y);
      });
      c.globalAlpha = 0.55;
      c.lineWidth = width * 3;
      c.stroke();
      c.globalAlpha = 1;
      return;
    }
    const [x0, y0, x1, y1] = pickBounds(pick);
    const x = (x0 + x1) / 2,
      y = y1 - 3;
    c.ellipse(
      x,
      y,
      Math.max(18, (x1 - x0) * 0.42),
      Math.max(5, (y1 - y0) * 0.1),
      0,
      0,
      TAU,
    );
    c.stroke();
  }

  function drawInk(t: number) {
    const c = S.ink;
    const { css } = S;
    c.setTransform(S.dpr, 0, 0, S.dpr, 0, 0);
    c.clearRect(0, 0, S.w, S.h);
    c.lineJoin = "round";
    if (!S.gl) drawWire(c);
    const bay = S.focus && cam.span < 15 ? S.focus : null;
    // Leader labels are collected first and placed after the fixed labels, so
    // they can step clear of each other at any orbit angle.
    const taken: number[][] = [];
    const leaders: {
      label: Label;
      x: number;
      y: number;
      words: string;
      title?: string;
      tone?: string;
      stamp?: string;
    }[] = [];
    for (const label of S.labels) {
      if (!shown(label)) continue;
      const [x, y, w] = project(label.at);
      if (w <= 0) continue;
      if (label.kind === "zone") {
        // Short canvases retain host and alert labels. Zones remain in Text view.
        if (S.w < 600) continue;
        c.font = `650 12px ${MONO}`;
        c.textAlign = "left";
        const words = label.text().toUpperCase();
        // A zone label slides along its wall instead of leaving the stage.
        const left = Math.min(S.w - c.measureText(words).width - 12, x);
        text(c, words, Math.max(12, left), y, css.muted);
      } else if (label.kind === "plate") {
        if (bay && label.host && label.host !== bay) continue;
        c.textAlign = "center";
        c.font = label.small
          ? "650 12px system-ui, sans-serif"
          : "750 13px system-ui, sans-serif";
        const title = label.title();
        let half = c.measureText(title).width / 2;
        c.fillStyle = css.card;
        c.shadowColor = "#00000055";
        c.shadowBlur = 12;
        c.beginPath();
        c.roundRect(x - half - 12, y - 16, half * 2 + 24, 22, 11);
        c.fill();
        c.shadowBlur = 0;
        text(c, title, x, y, css.ink);
        if (label.dot) {
          c.fillStyle = toneInk(label.dot());
          c.beginPath();
          c.arc(x - half - 9, y - 4.5, 3.5, 0, TAU);
          c.fill();
          half += 13;
        }
        c.font = `12px ${MONO}`;
        // A host plate stays tight at rest, so it never crosses a pipe. Its
        // subtitles appear on hover, on selection and inside the engine bay.
        const open = label.host
          ? [bay, S.hover?.host, S.selected?.host].includes(label.host)
          : label.urgent() ||
            [S.hover, S.selected].some(
              (pick) => pick?.kind === "manifold" && pick.id === label.id,
            );
        let drop = 17;
        const badge = label.badge?.();
        if (badge) {
          const width = c.measureText(badge[0]).width + 10;
          c.fillStyle = toneInk(badge[1]);
          c.beginPath();
          c.roundRect(x - width / 2, y + 4, width, 16, 8);
          c.fill();
          c.fillStyle = css.paper;
          c.fillText(badge[0], x, y + 14.5);
          half = Math.max(half, width / 2);
          drop += 17;
        }
        const lines = open ? label.lines() : [];
        lines.forEach(([words, tone]: Line, index: number) => {
          half = Math.max(half, c.measureText(words).width / 2);
          text(
            c,
            words,
            x,
            y + drop + index * 14,
            tone ? toneInk(tone) : css.muted,
          );
        });
        taken.push([
          x - half,
          y - 12,
          x + half,
          y + drop - 9 + lines.length * 14,
        ]);
      } else if (label.kind === "beacon") {
        const beat = t ? (t * 0.9 + Math.abs(label.at[0]) * 0.07) % 1 : 0.4;
        const color = css[label.alert.tone];
        c.strokeStyle = color;
        c.lineWidth = 1.5;
        c.globalAlpha = 1 - beat;
        c.beginPath();
        c.arc(x, y, 7 + beat * 13, 0, TAU);
        c.stroke();
        c.globalAlpha = 1;
        c.fillStyle = color;
        c.beginPath();
        c.moveTo(x, y - 8);
        c.lineTo(x + 7, y);
        c.lineTo(x, y + 8);
        c.lineTo(x - 7, y);
        c.fill();
        c.font = "750 12px system-ui, sans-serif";
        c.textAlign = "center";
        c.fillStyle = css.paper;
        c.fillText(label.alert.mark, x, y + 3);
      } else if (x < 0 || x > S.w || y < 0 || y > S.h) {
        // A leader label needs its anchor on the stage.
        continue;
      } else if (label.kind === "callout") {
        const [words, tone] = label.note();
        leaders.push({ label, x, y, title: label.title(), words, tone });
      } else if (label.host === bay) {
        const words = label.text();
        if (!words) continue;
        // Inside a bay, a quiet part is a dot. Its name appears when the
        // pointer comes close, the host is selected, or it needs attention.
        const near =
          S.pointer &&
          Math.hypot(S.pointer[0] - x, S.pointer[1] - y) < LABEL_REACH;
        if (!near && S.selected?.host !== bay && !label.urgent?.()) {
          c.fillStyle = css.muted;
          c.beginPath();
          c.arc(x, y, 2.5, 0, TAU);
          c.fill();
        } else
          leaders.push({
            label,
            x,
            y,
            words,
            stamp: label.kind === "stamp" ? label.stamp() : "",
          });
      }
    }
    for (const entry of leaders) {
      const { label, x, y } = entry;
      c.font = "700 12px system-ui, sans-serif";
      const indent = entry.title ? c.measureText(entry.title).width + 7 : 0;
      c.font = `12px ${MONO}`;
      const width = indent + c.measureText(entry.words).width;
      // A label near the edge slides back inside the stage.
      const left = Math.max(
        6,
        Math.min(
          S.w - width - 6,
          label.dx < 0 ? x + label.dx - 4 - width : x + label.dx + 4,
        ),
      );
      const depth = entry.stamp ? 32 : 15;
      let ly = y + label.dy;
      const clash = () =>
        taken.some(
          ([x0, y0, x1, y1]) =>
            left < x1 + 6 &&
            left + width > x0 - 6 &&
            ly - 9 < y1 &&
            ly - 9 + depth > y0,
        );
      for (let step = 0; step < 14 && clash(); step += 1) ly += 14;
      taken.push([left, ly - 9, left + width, ly - 9 + depth]);
      c.strokeStyle = css.muted;
      c.lineWidth = 0.75;
      c.beginPath();
      c.moveTo(x, y);
      c.lineTo(x + label.dx, ly);
      c.stroke();
      c.fillStyle = css.ink;
      c.beginPath();
      c.arc(x, y, 1.8, 0, TAU);
      c.fill();
      c.textAlign = "left";
      if (entry.title) {
        c.font = "700 12px system-ui, sans-serif";
        text(c, entry.title, left, ly + 3.5, css.ink);
        c.font = `12px ${MONO}`;
        text(
          c,
          entry.words,
          left + indent,
          ly + 3.5,
          entry.tone ? toneInk(entry.tone) : css.muted,
        );
        continue;
      }
      text(c, entry.words, left, ly + 3.5, css.ink);
      if (entry.stamp) {
        c.font = `750 12px ${MONO}`;
        const stampWidth = c.measureText(entry.stamp).width + 10;
        c.fillStyle = css.paper;
        c.fillRect(left, ly + 8, stampWidth, 17);
        c.strokeStyle = css.trace;
        c.lineWidth = 1.2;
        c.strokeRect(left, ly + 8, stampWidth, 17);
        c.fillStyle = css.trace;
        c.fillText(entry.stamp, left + 5, ly + 21);
      }
    }
    if (S.selected) reticle(c, S.selected, css.control, 1.6);
    if (S.hover && S.hover !== S.selected) reticle(c, S.hover, css.ink, 1.1);
    if (S.hover && S.pointer) {
      const lines = S.hover.tip();
      c.font = `12px ${MONO}`;
      const width =
        Math.max(
          ...lines.map(
            (line, index) => c.measureText(line).width * (index ? 1 : 1.12),
          ),
        ) + 18;
      const height = lines.length * 14 + 12;
      const x = Math.min(S.w - width - 6, S.pointer[0] + 16);
      const y = Math.max(6, Math.min(S.h - height - 6, S.pointer[1] + 16));
      c.fillStyle = css.card;
      c.strokeStyle = css.ink;
      c.lineWidth = 1;
      c.beginPath();
      c.roundRect(x, y, width, height, 12);
      c.fill();
      c.stroke();
      c.textAlign = "left";
      lines.forEach((line, index) => {
        c.font = index ? `12px ${MONO}` : "700 12px system-ui, sans-serif";
        c.fillStyle = index ? css.muted : css.ink;
        c.fillText(line, x + 9, y + 17 + index * 14);
      });
    }
  }

  function resize() {
    const frame = S.inkCanvas.parentElement as HTMLElement;
    const width = Math.max(1, frame.clientWidth),
      height = Math.max(1, frame.clientHeight);
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    if (width === S.w && height === S.h && dpr === S.dpr) return;
    Object.assign(S, { w: width, h: height, dpr });
    for (const canvas of [S.glCanvas, S.inkCanvas]) {
      canvas.width = Math.round(width * dpr);
      canvas.height = Math.round(height * dpr);
    }
  }

  function tick(dt: number, t: number) {
    if (!S.model) return;
    resize();
    S.idle += dt;
    const moving = easeCamera(dt);
    placeCamera();
    for (const step of S.ticks) step(dt);
    for (const entry of S.parts) entry.tick?.(dt);
    // A settled floor repaints at half rate. Motion stays legible and the fan stays quiet.
    S.skip = !S.skip && dt > 0 && !moving && S.idle > 4;
    if (S.skip) return;
    if (S.gl) drawGl(t);
    drawInk(t);
  }

  function hit(x: number, y: number): Pick | null {
    let best: Pick | null = null;
    let depth = Infinity;
    for (const pick of S.picks) {
      if (!shown(pick) || !pick.sphere) continue;
      const [x0, y0, x1, y1] = pickBounds(pick);
      const w = project(pick.sphere[0])[2];
      if (x >= x0 && x <= x1 && y >= y0 && y <= y1 && w < depth)
        [best, depth] = [pick, w];
    }
    if (best) return best;
    let near = 8;
    for (const pick of S.picks) {
      if (!shown(pick) || !pick.path) continue;
      for (const point of pick.path) {
        const [px, py] = project(point);
        const gap = Math.hypot(px - x, py - y);
        if (gap < near) [best, near] = [pick, gap];
      }
    }
    if (best) return best;
    const tan = Math.tan(cam.fov / 2);
    const nx = ((x / S.w) * 2 - 1) * tan * cam.aspect,
      ny = (1 - (y / S.h) * 2) * tan;
    const direction = [0, 1, 2].map(
      (axis) => cam.forward[axis] + cam.right[axis] * nx + cam.up[axis] * ny,
    );
    for (const pick of S.picks) {
      if (!pick.box) continue;
      let enter = -Infinity,
        leave = Infinity;
      for (let axis = 0; axis < 3; axis += 1) {
        const a = (pick.box[0][axis] - cam.eye[axis]) / direction[axis],
          b = (pick.box[1][axis] - cam.eye[axis]) / direction[axis];
        enter = Math.max(enter, Math.min(a, b));
        leave = Math.min(leave, Math.max(a, b));
      }
      if (enter <= leave && leave > 0 && enter < depth)
        [best, depth] = [pick, enter];
    }
    return best;
  }

  function wake() {
    S.idle = 0;
    Motion.kick();
  }

  // Find the orbit target and span that frame the given points at the goal
  // angle. Each pass recentres on the projected box and rescales to fill it.
  function frameOn(points: Vec[]) {
    const save = CAMERA_KEYS.map((key) => cam[key]);
    const { yaw, pitch, fov } = cam.goal;
    const target = [0, 1, 2].map(
      (axis) =>
        points.reduce((sum, point) => sum + point[axis], 0) / points.length,
    );
    let span = 20;
    for (let pass = 0; pass < 5; pass += 1) {
      Object.assign(cam, {
        yaw,
        pitch,
        fov,
        span,
        tx: target[0],
        ty: target[1],
        tz: target[2],
      });
      placeCamera();
      const box = [Infinity, -Infinity, Infinity, -Infinity];
      for (const point of points) {
        const [x, y] = project(point);
        const nx = (x / S.w) * 2 - 1,
          ny = 1 - (y / S.h) * 2;
        box[0] = Math.min(box[0], nx);
        box[1] = Math.max(box[1], nx);
        box[2] = Math.min(box[2], ny);
        box[3] = Math.max(box[3], ny);
      }
      const cx = (box[0] + box[1]) / 2,
        cy = (box[2] + box[3]) / 2;
      for (let axis = 0; axis < 3; axis += 1)
        target[axis] +=
          (cam.right[axis] * cx * cam.aspect + cam.up[axis] * cy) * span;
      // The vertical margin keeps the scene clear of the two HUD rows.
      span *=
        Math.max((box[1] - box[0]) / 2, ((box[3] - box[2]) / 2) * 1.2) * 1.07;
    }
    CAMERA_KEYS.forEach((key, index) => {
      cam[key] = save[index];
    });
    placeCamera();
    return { span, tx: target[0], ty: target[1], tz: target[2] };
  }

  const framed = () => (S.layers.quota ? [...S.extent, ...S.shelf] : S.extent);

  function fit() {
    S.free = false;
    Object.assign(cam.goal, frameOn(framed()));
    wake();
  }

  function focus(id: string | null, notify = true) {
    const state = id ? S.hosts.get(id) : null;
    S.focus = state ? id : null;
    if (state) {
      const { x, z } = state;
      const frame = frameOn(
        [0, 4.2].flatMap((y) => [
          [x - 7.6, y, z - 5.6],
          [x + 7.6, y, z - 5.6],
          [x + 7.6, y, z + 6.8],
          [x - 7.6, y, z + 6.8],
        ]),
      );
      S.free = false;
      Object.assign(cam.goal, frame, { span: Math.min(11.5, frame.span) });
      wake();
    } else {
      fit();
    }
    if (notify) S.cb.focus?.(S.focus);
  }

  function setMode(iso: boolean) {
    cam.iso = iso;
    cam.goal.fov = iso ? 0.12 : 0.62;
    if (iso)
      Object.assign(cam.goal, {
        yaw:
          Math.round((cam.goal.yaw - Math.PI / 4) / (Math.PI / 2)) *
            (Math.PI / 2) +
          Math.PI / 4,
        pitch: 0.6155,
      });
    if (S.focus) focus(S.focus, false);
    else if (S.model) fit();
  }

  function bind() {
    const canvas = S.inkCanvas;
    let drag: {
      at: [number, number];
      moved: boolean;
      yaw: number;
      pitch: number;
    } | null = null;
    const local = (event: MouseEvent): [number, number] => {
      const box = canvas.getBoundingClientRect();
      return [event.clientX - box.left, event.clientY - box.top];
    };
    const hoverAt = (point: [number, number] | null) => {
      S.pointer = point;
      const next = point ? hit(...point) : null;
      canvas.classList.toggle("is-hot", Boolean(next));
      if (next !== S.hover || next) {
        S.hover = next;
        wake();
      }
    };
    const listenerAbort = new AbortController();
    const { signal } = listenerAbort;
    disposers.push(() => listenerAbort.abort());
    canvas.addEventListener(
      "pointerdown",
      (event) => {
        drag = {
          at: local(event),
          moved: false,
          yaw: cam.goal.yaw,
          pitch: cam.goal.pitch,
        };
        canvas.setPointerCapture(event.pointerId);
      },
      { signal },
    );
    canvas.addEventListener(
      "pointermove",
      (event) => {
        const point = local(event);
        if (!drag) return hoverAt(point);
        const [dx, dy] = [point[0] - drag.at[0], point[1] - drag.at[1]];
        if (Math.hypot(dx, dy) > 4) drag.moved = true;
        if (!drag.moved) return;
        canvas.classList.add("is-drag");
        S.hover = null;
        cam.goal.yaw = drag.yaw - dx * 0.006;
        cam.goal.pitch = Math.min(
          1.45,
          Math.max(0.12, drag.pitch + dy * 0.005),
        );
        wake();
      },
      { signal },
    );
    const release = (event: PointerEvent) => {
      if (!drag) return;
      const moved = drag.moved;
      drag = null;
      canvas.classList.remove("is-drag");
      if (moved || event.type !== "pointerup") return;
      const pick = hit(...local(event));
      S.selected = pick;
      if (pick) S.cb.pick?.(pick.kind, pick.id);
      wake();
    };
    canvas.addEventListener("pointerup", release, { signal });
    canvas.addEventListener("pointercancel", release, { signal });
    canvas.addEventListener("pointerleave", () => hoverAt(null), { signal });
    canvas.addEventListener(
      "dblclick",
      (event) => {
        const pick = hit(...local(event));
        focus(pick?.host ?? (pick?.kind === "host" ? pick.id : null));
      },
      { signal },
    );
    canvas.addEventListener(
      "wheel",
      (event) => {
        event.preventDefault();
        const limit = frameOn(framed()).span * 1.6;
        cam.goal.span = Math.min(
          limit,
          Math.max(4.5, cam.goal.span * Math.exp(event.deltaY * 0.0014)),
        );
        S.free = true;
        if (S.focus && cam.goal.span > 19) focus(null);
        wake();
      },
      { passive: false, signal },
    );
    canvas.addEventListener(
      "keydown",
      (event) => {
        const turns: Record<string, number[]> = {
          ArrowLeft: [0.12, 0],
          ArrowRight: [-0.12, 0],
          ArrowUp: [0, 0.08],
          ArrowDown: [0, -0.08],
        };
        const zooms: Record<string, number> = {
          "+": 0.85,
          "=": 0.85,
          "-": 1.18,
        };
        const turn = turns[event.key];
        const zoom = zooms[event.key];
        if (!turn && !zoom) return;
        event.preventDefault();
        if (turn) {
          cam.goal.yaw += turn[0];
          cam.goal.pitch = Math.min(
            1.45,
            Math.max(0.12, cam.goal.pitch + turn[1]),
          );
        } else {
          cam.goal.span = Math.max(4.5, cam.goal.span * zoom);
          S.free = true;
        }
        wake();
      },
      { signal },
    );
    const observer = new ResizeObserver(() => {
      resize();
      if (S.model && !S.framed && S.w > 1) {
        S.framed = true;
        Object.assign(cam, frameOn(framed()));
        cam.span *= 1.5;
        focus(S.focus, false);
      } else if (S.model && !S.free) {
        // A resized stage reframes its subject unless the operator zoomed by hand.
        focus(S.focus, false);
      }
      wake();
    });
    observer.observe(canvas.parentElement as HTMLElement);
    disposers.push(() => observer.disconnect());
    S.glCanvas.addEventListener(
      "webglcontextlost",
      (event) => event.preventDefault(),
      { signal },
    );
    S.glCanvas.addEventListener(
      "webglcontextrestored",
      () => {
        setupGl();
        S.sig = "";
        if (S.model) setModel(S.model);
      },
      { signal },
    );
  }

  function setModel(model: FloorModel) {
    S.model = model;
    if (model.signature !== S.sig) {
      S.sig = model.signature;
      S.hover = null;
      S.selected = null;
      buildScene();
      if (S.focus && !S.hosts.has(S.focus)) S.focus = null;
      if (S.w > 1) {
        if (!S.framed) {
          Object.assign(cam, frameOn(framed()));
          cam.span *= 1.5;
        }
        S.framed = true;
        if (S.focus) focus(S.focus, false);
        else fit();
      }
    } else {
      for (const view of model.hosts) {
        const state = S.hosts.get(view.id);
        if (state) state.view = view;
      }
      model.links.forEach((link) => {
        const state = S.links.get(linkKey(link));
        if (state) state.link = link;
      });
      model.manifolds.forEach((view) => {
        const entry = S.manifolds.get(view.kind);
        if (entry) entry.view = view;
      });
      S.providers.forEach((entry, index) => {
        entry.view = model.providers[index];
      });
    }
    wake();
  }

  readPalette();
  setupGl();
  bind();
  disposers.push(Motion.add({ active: () => S.active && S.idle < 2, tick }));
  return {
    /** False when WebGL2 is unavailable and the ink layer draws a wireframe instead. */
    webgl: Boolean(S.gl),
    setModel,
    focus,
    setMode,
    fit,
    get iso() {
      return cam.iso;
    },
    get focused() {
      return S.focus;
    },
    setActive(active: boolean) {
      S.active = active;
      if (active) wake();
    },
    setLayer(name: LayerName, on: boolean) {
      if (S.layers[name] === on) return;
      S.layers[name] = on;
      // The provider shelf changes what a whole-fleet view has to show.
      if (name === "quota" && S.model && !S.focus && !S.free) fit();
      if (S.hover && !shown(S.hover)) S.hover = null;
      wake();
    },
    theme() {
      readPalette();
      wake();
    },
    // Mark a node as selected from outside the stage, for example from an alert.
    select(kind: string, id: string) {
      S.selected =
        S.picks.find((pick) => pick.kind === kind && pick.id === id) ?? null;
      wake();
    },
    /** Stop the clock subscription, resize observer, canvas listeners and WebGL cache. */
    destroy() {
      S.active = false;
      for (const dispose of disposers.splice(0)) dispose();
      if (S.gl) {
        for (const entry of S.cache.values()) {
          if (entry.vao) S.gl.deleteVertexArray(entry.vao);
          if (entry.lineVao) S.gl.deleteVertexArray(entry.lineVao);
        }
        S.cache.clear();
      }
    },
  };
}
export type FloorStage = ReturnType<typeof createFloorStage>;

// ---------------------------------------------------------------------------
// Isometric SVG drawing, shared by the factory stack and the memory pyramid.
// ---------------------------------------------------------------------------

const ISO_X = 0.866;
const ISO_Y = 0.5;

function iso(x: number, y: number, z: number) {
  return [(x - y) * ISO_X, (x + y) * ISO_Y - z];
}

const poly = (list: Vec[], cssClass: string) =>
  svg("polygon", {
    points: list.map((point) => point.map(fix).join(",")).join(" "),
    class: cssClass,
  });
const rect = (x: number, y: number, width: number, depth: number): Vec[] => [
  [x, y],
  [x + width, y],
  [x + width, y + depth],
  [x, y + depth],
];

// Extrude a convex footprint. Only the faces towards the viewer are drawn, in
// three tones: top, left and right.
function prism(footprint: Vec[], z: number, height: number) {
  const faces: SVGElement[] = [];
  footprint.forEach(([ax, ay], index) => {
    const [bx, by] = footprint[(index + 1) % footprint.length];
    const nx = by - ay;
    const ny = ax - bx;
    if (nx + ny <= 0) return;
    faces.push(
      poly(
        [
          iso(ax, ay, z + height),
          iso(bx, by, z + height),
          iso(bx, by, z),
          iso(ax, ay, z),
        ],
        ny > nx ? "face-left" : "face-right",
      ),
    );
  });
  faces.push(
    poly(
      footprint.map(([x, y]) => iso(x, y, z + height)),
      "face-top",
    ),
  );
  return faces;
}

const slab = (
  x: number,
  y: number,
  z: number,
  width: number,
  depth: number,
  height: number,
) => prism(rect(x, y, width, depth), z, height);

export interface StackEntry {
  slot: string;
  layer: string;
  status: string;
}
const stackWords: Record<string, string> = {
  configured: "Configured",
  "contract-only": "Contract",
  disabled: "Disabled",
};

// Five layer plates carry one raised block per component. A disabled slot is
// drawn as a dashed outline, so an empty seat still shows where a part fits.
export function stackDiagram(onSelect: (slot: string) => void) {
  const root = svg("svg", {
    class: "dia stack-dia",
    viewBox: "-100 -12 500 388",
    role: "group",
    "aria-label": "Factory stack with five layers",
  });
  const layers = new Map<
    string,
    { name: string; count: SVGElement; detail: SVGElement; row: SVGElement }
  >();
  const tiles = new Map<string, SVGElement>();
  let open = false;
  const plates = svg("g");
  const rows = svg("g");
  Object.entries(layerNames).forEach(([layer, name], index) => {
    const plate = svg("g", { class: `plate p-${index} layer-${layer}` });
    const count = svg("text", { x: 158, y: 84, class: "plate-label" });
    const detail = svg("text", {
      x: 158,
      y: 99,
      class: "plate-detail node-caption",
    });
    plate.append(...slab(0, 0, 0, 170, 110, 6), count, detail);
    // Lower plates are painted first so the plate above covers them.
    plates.prepend(plate);
    const row = svg("g", { class: `plate p-${index} layer-${layer}` });
    rows.append(row);
    layers.set(layer, { name, count, detail, row });
  });
  root.append(plates, rows);
  const label = (slot: string) => componentNames[slot] ?? slot;
  return {
    root,
    update(entries: StackEntry[]) {
      for (const [layer, { name, count, detail, row }] of layers) {
        const members = entries.filter((entry) => entry.layer === layer);
        members.forEach(({ slot, status }, index) => {
          let tile = tiles.get(slot);
          if (!tile) {
            tile = svg("g", { role: "button", tabindex: open ? "0" : "-1" });
            // A fifth block starts a second rank behind the first, so a full layer stays on its plate.
            tile.append(
              svg("title", {}, label(slot)),
              ...slab(
                10 + (index % 4) * 38,
                76 - Math.floor(index / 4) * 34,
                6,
                26,
                26,
                7,
              ),
            );
            tile.addEventListener("click", () => onSelect(slot));
            tile.addEventListener(
              "keydown",
              activate(() => onSelect(slot)) as EventListener,
            );
            row.append(tile);
            tiles.set(slot, tile);
          }
          tile.setAttribute("class", `tile is-${status}`);
          tile.setAttribute(
            "aria-label",
            `${label(slot)}, ${name}, ${stackWords[status] ?? status}`,
          );
        });
        const ready = members.filter(
          ({ status }) => status === "configured",
        ).length;
        count.textContent = `${name} · ${ready}/${members.length}`;
        // Long layers wrap onto a second line so the label stays inside the sheet.
        const names = members.map(({ slot }) => label(slot));
        const split =
          names.length > 2 ? Math.ceil(names.length / 2) : names.length;
        detail.textContent = "";
        detail.append(
          ...[names.slice(0, split), names.slice(split)]
            .filter((line) => line.length)
            .map((line, at) =>
              svg("tspan", { x: 158, dy: at ? 12 : 0 }, line.join(" · ")),
            ),
        );
      }
    },
    select(slot: string | null) {
      for (const [key, tile] of tiles)
        tile.setAttribute("aria-pressed", String(key === slot));
    },
    setOpen(next: boolean) {
      open = next;
      root.classList.toggle("is-exploded", open);
      for (const tile of tiles.values())
        tile.setAttribute("tabindex", open ? "0" : "-1");
    },
  };
}

// Three stepped tiers: a small hot top, the skill shelf and the wide vault.
export interface PyramidTier {
  id: string;
  name: string;
  note: string;
  label: string;
  tone?: string;
}
export function pyramidDiagram(
  tiers: PyramidTier[],
  onPick: (id: string) => void,
): Mechanism {
  const root = svg("svg", {
    class: "dia pyramid",
    viewBox: "-104 -122 208 178",
    role: "group",
    "aria-label": "Memory tiers",
  });
  tiers.forEach((tier, index) => {
    const size = [44, 72, 100][index];
    const base = (2 - index) * 34;
    const group = hotspot(
      tier.label,
      () => onPick(tier.id),
      `tier tier-${index} ${tier.tone ?? ""}`,
    );
    group.append(...slab(-size / 2, -size / 2, base, size, size, 26));
    // The name sits on the left face and the reading on the right face.
    const [lx, ly] = iso(0, size / 2, base + 13);
    const [rx, ry] = iso(size / 2, 0, base + 13);
    group.append(
      svg(
        "text",
        {
          x: fix(lx),
          y: fix(ly + 4),
          class: "tier-name",
          "text-anchor": "middle",
        },
        tier.name,
      ),
      svg(
        "text",
        {
          x: fix(rx),
          y: fix(ry + 4),
          class: "tier-note",
          "text-anchor": "middle",
        },
        tier.note,
      ),
    );
    // Lower tiers are painted first so the tier above covers them.
    root.prepend(group);
  });
  return { root };
}

// ---------------------------------------------------------------------------
// Flat SVG mechanisms. Words arrive from ui.js, and geometry stays here.
// ---------------------------------------------------------------------------

// Centrifugal governor: a zoned dial, a needle and a pair of flyballs that
// spread and spin faster as resource pressure rises.
export function governorDial() {
  const root = svg("svg", {
    class: "dia gov",
    viewBox: "0 0 132 78",
    role: "img",
    "aria-label": "Governor dial",
  });
  const arc = (from: number, to: number, cssClass: string) => {
    const point = (ratio: number, radius: number) => [
      36 + radius * Math.cos(Math.PI * (1 + ratio)),
      62 + radius * Math.sin(Math.PI * (1 + ratio)),
    ];
    const [a, b] = [point(from, 28), point(to, 28)];
    return svg("path", {
      d: `M${a.map(fix).join(" ")}A28 28 0 0 1 ${b.map(fix).join(" ")}`,
      class: `zone ${cssClass}`,
    });
  };
  const ticks = svg("path", {
    class: "dial-ticks",
    d: Array.from({ length: 11 }, (_, index) => {
      const angle = Math.PI * (1 + index / 10);
      const inner = index % 5 ? 21 : 18.5;
      return `M${fix(36 + inner * Math.cos(angle))} ${fix(62 + inner * Math.sin(angle))}L${fix(36 + 24 * Math.cos(angle))} ${fix(62 + 24 * Math.sin(angle))}`;
    }).join(""),
  });
  const needle = svg("path", { d: "M36 62L36 37", class: "needle" });
  const balls = svg("g", { class: "flyballs" });
  const arms = [svg("path"), svg("path")];
  const weights = [svg("circle", { r: 4.2 }), svg("circle", { r: 4.2 })];
  const collar = svg("rect", {
    x: 93,
    width: 10,
    height: 4,
    rx: 1,
    class: "collar",
  });
  balls.append(
    svg("path", { d: "M98 14V68M88 68H108", class: "spindle" }),
    ...arms,
    collar,
    ...weights,
  );
  const lamp = svg("circle", { cx: 122, cy: 62, r: 5, class: "lamp" });
  root.append(
    arc(0, 0.6, "good"),
    arc(0.6, 0.85, "warn"),
    arc(0.85, 1, "bad"),
    ticks,
    needle,
    svg("circle", { cx: 36, cy: 62, r: 3.2, class: "hub" }),
    balls,
    lamp,
  );
  const state = { ratio: 0, shown: 0, speed: 0, phase: 0.6 };
  const draw = () => {
    needle.setAttribute(
      "transform",
      `rotate(${fix(-90 + state.shown * 180)} 36 62)`,
    );
    const spread = 0.3 + state.shown * 0.85;
    const drop = 26 * Math.cos(spread);
    weights.forEach((weight, index) => {
      const x =
        98 + (index ? -1 : 1) * 26 * Math.sin(spread) * Math.cos(state.phase);
      weight.setAttribute("cx", String(fix(x)));
      weight.setAttribute("cy", String(fix(16 + drop)));
      arms[index].setAttribute(
        "d",
        `M98 16L${fix(x)} ${fix(16 + drop)}L98 ${fix(16 + drop * 1.75)}`,
      );
    });
    collar.setAttribute("y", String(fix(14 + drop * 1.75)));
  };
  draw();
  const destroy = Motion.add({
    active: () =>
      root.isConnected &&
      (state.speed > 0 || Math.abs(state.ratio - state.shown) >= 0.002),
    tick(dt) {
      state.shown +=
        (state.ratio - state.shown) * (dt ? 1 - Math.exp(-dt * 4) : 1);
      state.phase += dt * state.speed;
      draw();
    },
  });
  return {
    root,
    destroy,
    set(ratio: number, tone: string, admit: boolean | null) {
      state.ratio = clamp(ratio);
      state.speed = tone === "pending" ? 0 : 1.4 + state.ratio * 5;
      setTone(root, tone);
      lamp.setAttribute(
        "class",
        `lamp ${admit == null ? "" : admit ? "good" : "bad"}`,
      );
      Motion.kick();
    },
  };
}

/**
 * The mark inside a 16-unit status ring, by tone. An unknown or empty tone
 * draws a dashed ring: not set up, or not checked.
 */
export const HEALTH_MARKS: Record<string, string> = {
  good: "M-3 0.2L-1 2.3L3.1 -2.1",
  warn: "M0 -3.3V0.8M0 3.2V3.3",
  bad: "M-2.3 -2.3L2.3 2.3M2.3 -2.3L-2.3 2.3",
};

// End-to-end trace conduit: a service canvas. Each part is a card with one
// health ring, and packets ride the links between parts that are working.
export interface ConduitNode {
  id: string;
  title: string;
  /** One plain status word or two. */
  sub: string;
  /** The technical name, shown in the tooltip. */
  term?: string;
  caption?: string;
  tone?: string;
  live: boolean;
  /** Not set up, and the pipeline works without it. */
  optional?: boolean;
}
export interface ConduitModel {
  sources: ConduitNode[];
  hops: ConduitNode[];
  branches: ConduitNode[];
}
export function conduitDiagram(
  { sources, hops, branches }: ConduitModel,
  onPick: (id: string) => void,
): Mechanism {
  const WIDTH = 640;
  const CARD = 114;
  const all = [...sources, ...hops, ...branches];
  // With nothing set up the canvas is a map of the pipeline. Otherwise the
  // missing optional parts move to a tray, out of the working path.
  const started = all.some((entry) => entry.tone);
  const used = (entry: ConduitNode) => !started || !entry.optional;
  const agents = sources.some(used) ? sources.filter(used) : sources;
  const steps = hops.filter(used);
  const ends = branches.filter(used);
  const tray = all.filter(
    (entry) => ![...agents, ...steps, ...ends].includes(entry),
  );

  const pipes = svg("g");
  const nodes = svg("g");
  const beads = svg("g", { "aria-hidden": "true" });
  const pipe = (from: number[], to: number[], live: boolean) => {
    const bend = (from[0] + to[0]) / 2;
    const path = svg("path", {
      d: `M${from.map(fix).join(" ")}C${fix(bend)} ${fix(from[1])} ${fix(bend)} ${fix(to[1])} ${to.map(fix).join(" ")}`,
      class: `duct ${live ? "" : "is-still"}`,
    }) as SVGPathElement;
    pipes.append(path);
    // Live ducts carry two still beads: one at the inlet and one at the
    // midpoint, which this symmetric curve reaches halfway between the ends.
    if (live)
      for (const [cx, cy] of [
        from,
        [(from[0] + to[0]) / 2, (from[1] + to[1]) / 2],
      ])
        beads.append(
          svg("circle", { r: 2, cx: fix(cx), cy: fix(cy), class: "bead" }),
        );
  };
  const ring = (tone = "", x = 0, y = 0) => {
    const mark = svg("g", {
      class: "health",
      transform: `translate(${x} ${y})`,
    });
    mark.append(svg("circle", { r: 6.2 }));
    if (HEALTH_MARKS[tone]) mark.append(svg("path", { d: HEALTH_MARKS[tone] }));
    return mark;
  };
  const card = (
    entry: ConduitNode,
    x: number,
    y: number,
    width: number,
    height: number,
  ) => {
    const group: SVGElement = hotspot(
      `${entry.title}. ${entry.sub}`,
      () => {
        onPick(entry.id);
        // The inspector narrows the canvas; keep the picked part in view.
        requestAnimationFrame(() =>
          group.scrollIntoView?.({ block: "nearest", inline: "center" }),
        );
      },
      `hop ${entry.tone || "off"}`,
    );
    const tooltip = group.querySelector("title");
    if (tooltip && entry.term)
      tooltip.textContent = `${entry.title}: ${entry.sub}\n${entry.term}`;
    group.setAttribute("transform", `translate(${fix(x)} ${fix(y)})`);
    group.append(svg("rect", { width, height, rx: 8, class: "slab" }));
    nodes.append(group);
    return group;
  };
  const part = (entry: ConduitNode, x: number, mid: number, height: number) => {
    const group = card(entry, x, mid - height / 2, CARD, height);
    group.append(
      svg("text", { x: 10, y: 18, class: "node-title" }, entry.title),
      ring(entry.tone, 16, 32),
      svg("text", { x: 27, y: 36.5, class: "node-status" }, entry.sub),
    );
    if (entry.caption && height > 50)
      group.append(
        svg("text", { x: 10, y: 55, class: "node-caption" }, entry.caption),
      );
  };

  const SOURCE = { height: 46, step: 54 };
  const STEP = { height: 66, step: 84 };
  const height = Math.max(
    (agents.length - 1) * SOURCE.step + SOURCE.height,
    (ends.length - 1) * STEP.step + STEP.height,
  );
  const mid = height / 2;
  const column = (index: number) =>
    (index * (WIDTH - CARD)) / (steps.length + 1);
  const spread = (index: number, count: number, step: number) =>
    mid + (index - (count - 1) / 2) * step;

  agents.forEach((entry, index) => {
    const y = spread(index, agents.length, SOURCE.step);
    pipe([CARD, y], [column(1), mid], entry.live);
    part(entry, 0, y, SOURCE.height);
  });
  steps.forEach((entry, index) => {
    if (index)
      pipe([column(index) + CARD, mid], [column(index + 1), mid], entry.live);
    part(entry, column(index + 1), mid, STEP.height);
  });
  ends.forEach((entry, index) => {
    const y = spread(index, ends.length, STEP.step);
    const x = column(steps.length + 1);
    pipe([column(steps.length) + CARD, mid], [x, y], entry.live);
    part(entry, x, y, STEP.height);
  });

  // The tray: one dashed group of small chips, wrapped to the canvas width.
  let bottom = height;
  if (tray.length) {
    const label = "Optional, not set up";
    const top = height + 14;
    let x = 146;
    let y = top + 7;
    const frame = svg("rect", { y: top, width: WIDTH, rx: 8, class: "tray" });
    pipes.append(
      frame,
      svg("text", { x: 12, y: top + 24, class: "node-caption" }, label),
    );
    tray.forEach((entry) => {
      const width = Math.ceil(entry.title.length * 7.2) + 38;
      if (x + width > WIDTH - 8) {
        x = 146;
        y += 32;
      }
      card(entry, x, y, width, 26).append(
        ring("", 14, 13),
        svg("text", { x: 26, y: 17.5, class: "node-title" }, entry.title),
      );
      x += width + 8;
    });
    bottom = y + 33;
    frame.setAttribute("height", String(bottom - top));
  }

  const root = svg("svg", {
    class: "dia conduit",
    viewBox: `-2 -2 ${WIDTH + 4} ${fix(bottom + 4)}`,
    role: "group",
    "aria-label": "Trace pipeline",
  });
  root.append(pipes, beads, nodes);
  return { root };
}

// Rule projection fan: one source lens, one beam for each harness.
export interface FanRow {
  harness: string;
  template?: string;
  sync_status: string;
  present: boolean;
  lines: number;
}
export function fanDiagram<R extends FanRow>(
  core: { lines: number } | null | undefined,
  rows: R[],
  onPick: (row: R | null) => void,
  options?: { optionalCore?: boolean },
): Mechanism {
  const height = Math.max(rows.length, 2) * 52 + 16;
  const mid = height / 2;
  const root = svg("svg", {
    class: "dia fan",
    viewBox: `0 0 560 ${height}`,
    role: "group",
    "aria-label": `core.md projects to ${rows.length} harnesses`,
  });
  rows.forEach((row, index) => {
    const y = 34 + index * 52;
    const name = harnessNames[row.harness] ?? row.harness;
    const status = projectionLabels[row.sync_status] ?? row.sync_status;
    const group = hotspot(
      `${name}, ${status}`,
      () => onPick(row),
      `fan-edge is-${row.sync_status}`,
    );
    group.append(
      svg("path", { d: `M150 ${mid}L378 ${y - 9}V${y + 9}Z`, class: "beam" }),
      svg("path", { d: `M150 ${mid}C268 ${mid} 260 ${y} 378 ${y}` }),
      svg("rect", {
        x: 382,
        y: y - 20,
        width: 172,
        height: 40,
        rx: 5,
        class: "slab",
      }),
      svg(
        "text",
        {
          x: 394,
          y: y - 3,
          class: "node-title",
          ...(name.length > 12
            ? { textLength: 100, lengthAdjust: "spacingAndGlyphs" }
            : {}),
        },
        name,
      ),
      svg("text", { x: 394, y: y + 13, class: "node-status" }, status),
      svg(
        "text",
        { x: 544, y: y + 4, class: "node-caption end" },
        `${row.present ? row.lines : "–"} ln`,
      ),
    );
    root.append(group);
  });
  const source = hotspot(
    "core.md shared source",
    () => onPick(null),
    `fan-source ${core ? "" : "is-missing"}`,
  );
  source.append(
    svg("rect", {
      x: 8,
      y: mid - 26,
      width: 124,
      height: 52,
      rx: 4,
      class: "slab source",
    }),
    svg("path", {
      d: `M136 ${mid - 20}Q156 ${mid} 136 ${mid + 20}Q124 ${mid} 136 ${mid - 20}Z`,
      class: "lens",
    }),
    svg(
      "text",
      { x: 70, y: mid - 2, "text-anchor": "middle", class: "node-title" },
      "core.md",
    ),
    svg(
      "text",
      { x: 70, y: mid + 13, "text-anchor": "middle", class: "node-caption" },
      core
        ? `${core.lines} ln`
        : options?.optionalCore
          ? "optional"
          : "not set",
    ),
  );
  root.append(source);
  return { root };
}

// Gear-driven hook conveyor. Work tokens ride the belt. A guard gate is a
// detent that stops each token until the gate lifts. An advisor is a side tap
// with a pressure gauge that never stops the line.
export interface ConveyorStage {
  name: string;
  guards: number;
  advisors: number;
  dim: string;
  guardWords: string;
  guardNote: string;
  advisorWords: string;
  emptyWords: string;
  label: string;
}
export function conveyorDiagram(
  stages: ConveyorStage[],
  onPick: (name: string) => void,
): Mechanism {
  const root = svg("svg", {
    class: "dia conveyor",
    viewBox: "0 0 1000 226",
    role: "group",
    "aria-label": `Hook conveyor: ${stages.map(({ name }) => name).join(", then ")}`,
  });
  const belt = svg("path", {
    d: "M74 96H926A26 26 0 0 1 926 148H74A26 26 0 0 1 74 96Z",
    class: "belt",
  });
  // A drive pinion below the left pulley turns the belt. Its centre sits one
  // pitch-circle sum away, so the teeth stay meshed.
  const toward = 2.2;
  const reach = (3.4 * (14 + 8)) / 2;
  const cogs = [
    [74, 122, 14, 1],
    [926, 122, 14, 1],
    [
      fix(74 + reach * Math.cos(toward)),
      fix(122 + reach * Math.sin(toward)),
      8,
      -14 / 8,
    ],
  ].map(([x, y, teeth, ratio]) => {
    const cog = svg("path", {
      d: gearPath(teeth, 3.4, teeth > 8 ? 6 : 4),
      class: "cog",
      "fill-rule": "evenodd",
    });
    return {
      cog,
      x,
      y,
      ratio,
      phase: ratio < 0 ? meshAngle(0, 14, 8, toward) : 0,
    };
  });
  root.append(belt, ...cogs.map(({ cog }) => cog));
  const stops: { x: number; bar: SVGElement }[] = [];
  // Stations share the belt evenly, so four or five hook stages both fit.
  const pitch = stages.length > 1 ? 642 / (stages.length - 1) : 0;
  stages.forEach((stage, index) => {
    const x = fix(stages.length > 1 ? 180 + index * pitch : 500);
    const group = hotspot(
      stage.label,
      () => onPick(stage.name),
      "station-group",
    );
    group.append(
      svg(
        "text",
        { x, y: 20, "text-anchor": "middle", class: "node-title" },
        stage.name,
      ),
      svg("circle", { cx: x, cy: 96, r: 4.5, class: "station" }),
    );
    if (stage.guards) {
      const bar = svg("rect", {
        x: x - 4,
        y: 44,
        width: 8,
        height: 34,
        rx: 2,
        class: "gate",
      });
      group.append(
        svg("path", {
          d: `M${x - 20} 96V36H${x + 20}V96`,
          class: `gantry ${stage.dim === "guard" ? "is-dim" : ""}`,
        }),
        bar,
        svg(
          "text",
          { x, y: 184, "text-anchor": "middle", class: "gate-label" },
          stage.guardWords,
        ),
        svg(
          "text",
          { x, y: 206, "text-anchor": "middle", class: "node-caption" },
          stage.guardNote,
        ),
      );
      if (stage.dim === "guard") bar.classList.add("is-dim");
      else stops.push({ x, bar });
    }
    if (stage.advisors) {
      const turn = -120 + Math.min(stage.advisors, 6) * 40;
      const tap = svg("g", {
        class: `tap-group ${stage.dim === "advisor" ? "is-dim" : ""}`,
      });
      tap.append(
        svg("path", { d: `M${x + 44} 96V70`, class: "tap" }),
        svg("circle", { cx: x + 44, cy: 56, r: 14, class: "tap dial" }),
        svg("path", {
          d: `M${x + 44} 56V45`,
          class: "needle",
          transform: `rotate(${turn} ${x + 44} 56)`,
        }),
        svg(
          "text",
          { x: x + 64, y: 60, class: "tap-label" },
          stage.advisorWords,
        ),
      );
      group.append(tap);
    }
    if (!stage.guards && !stage.advisors) {
      group.append(
        svg(
          "text",
          { x, y: 184, "text-anchor": "middle", class: "node-caption" },
          stage.emptyWords,
        ),
      );
    }
    root.append(group);
  });
  const tokens = [0, 1, 2].map(() =>
    svg("rect", { y: 84, width: 16, height: 11, rx: 2, class: "token" }),
  );
  root.append(...tokens);
  // Each leg is a run to the next stop followed by a dwell at the detent.
  const speed = 120,
    dwell = 0.9;
  const legs = [...stops.map(({ x }) => x - 16), 920];
  const total =
    legs.reduce(
      (sum, x, index) => sum + (x - (index ? legs[index - 1] : 60)) / speed,
      0,
    ) +
    stops.length * dwell;
  const place = (t: number) => {
    const held = stops.map(() => 0);
    tokens.forEach((token, index) => {
      let clock = (t + (index * total) / tokens.length) % total;
      let x = 60;
      for (let leg = 0; leg < legs.length; leg += 1) {
        const travel = (legs[leg] - x) / speed;
        if (clock < travel) {
          x += clock * speed;
          break;
        }
        clock -= travel;
        x = legs[leg];
        if (leg < stops.length) {
          if (clock < dwell) {
            held[leg] = Math.max(
              held[leg],
              clock < dwell * 0.6
                ? 1
                : 1 - (clock - dwell * 0.6) / (dwell * 0.4),
            );
            break;
          }
          clock -= dwell;
        }
      }
      token.setAttribute("x", String(fix(x)));
    });
    stops.forEach(({ bar }, index) =>
      bar.setAttribute("y", String(fix(44 + held[index] * 18))),
    );
    belt.setAttribute("stroke-dashoffset", String(fix(-t * speed)));
    for (const { cog, x, y, ratio, phase } of cogs) {
      cog.setAttribute(
        "transform",
        `translate(${x} ${y}) rotate(${fix(((phase + ((t * speed) / 23.8) * ratio) * 180) / Math.PI)})`,
      );
    }
  };
  // The belt rests at idle; nothing in the hook gate is in flight here.
  place(0);
  return { root };
}

// Schedule escapement: one lane for each timer platform on a shared time axis.
// The escape wheel rests at idle; the lanes carry the schedule.
export interface EscapementJob {
  id: string;
  marks: number[];
  band: boolean;
  next: number | null;
  tone: string;
  label: string;
}
export interface EscapementModel {
  ticks: { at: number; label: string | null }[];
  lanes: { name: string; note: string; jobs: EscapementJob[] }[];
  now: number | null;
}
export function escapementDiagram(
  { ticks, lanes, now }: EscapementModel,
  onPick: (id: string) => void,
): Mechanism {
  const height = 56 + lanes.length * 38;
  const root = svg("svg", {
    class: "dia escapement",
    viewBox: `0 0 1000 ${height}`,
    role: "group",
    "aria-label": "Scheduled jobs timeline",
  });
  const x = (at: number) => fix(150 + at * 836);
  const axis = svg("g", { class: "axis" });
  for (const tick of ticks) {
    axis.append(
      svg("path", {
        d: `M${x(tick.at)} ${tick.label ? 22 : 28}V${height - 6}`,
        class: tick.label ? "major" : "minor",
      }),
    );
    if (tick.label)
      axis.append(
        svg(
          "text",
          {
            x: x(tick.at),
            y: 14,
            "text-anchor": "middle",
            class: "node-caption",
          },
          tick.label,
        ),
      );
  }
  root.append(axis);
  lanes.forEach((lane, index) => {
    const y = 50 + index * 38;
    root.append(
      svg("text", { x: 142, y: y + 12, class: "node-title end" }, lane.name),
      svg("text", { x: 142, y: y + 25, class: "node-caption end" }, lane.note),
      svg("path", { d: `M150 ${y + 16}H986`, class: "lane-rail" }),
    );
    for (const job of lane.jobs) {
      const group = hotspot(
        job.label,
        () => onPick(job.id),
        `job ${job.tone ?? ""}`,
      );
      if (job.band)
        group.append(
          svg("rect", {
            x: 150,
            y: y + 9,
            width: 836,
            height: 14,
            class: "band",
          }),
        );
      else
        group.append(
          svg("path", {
            d: job.marks.map((at) => `M${x(at)} ${y + 4}V${y + 28}`).join(""),
            class: "fire",
          }),
        );
      if (job.next != null) {
        const nx = x(job.next);
        group.append(
          svg("path", {
            d: `M${nx} ${y + 6}L${nx + 7} ${y + 16}L${nx} ${y + 26}L${nx - 7} ${y + 16}Z`,
            class: "next",
          }),
        );
      }
      root.append(group);
    }
  });
  if (now != null)
    root.append(
      svg("path", { d: `M${x(now)} 20V${height - 4}`, class: "now" }),
    );
  // Ratchet wheel and anchor.
  const wheel = svg("path", {
    class: "cog ratchet",
    "fill-rule": "evenodd",
    d: `M${Array.from({ length: 15 }, (_, tooth) => {
      const a = (tooth * TAU) / 15;
      return `${fix(15 * Math.cos(a))} ${fix(15 * Math.sin(a))}L${fix(10.5 * Math.cos(a + 0.36))} ${fix(10.5 * Math.sin(a + 0.36))}`;
    }).join("L")}ZM3 0A3 3 0 1 0 -3 0A3 3 0 1 0 3 0Z`,
  });
  const anchor = svg("path", {
    d: "M-15 6L-11 -4L0 -9L11 -4L15 6L10 -1L0 -5L-10 -1Z",
    class: "anchor",
  });
  root.append(wheel, anchor);
  const place = (t: number) => {
    const beat = Math.floor(t),
      part = Math.min(1, (t - beat) * 5);
    const eased = 1 - (1 - part) ** 3;
    wheel.setAttribute(
      "transform",
      `translate(22 18) scale(0.82) rotate(${fix((beat + eased) * 24)})`,
    );
    // The anchor rocks to the other pallet on each beat, then rests.
    anchor.setAttribute(
      "transform",
      `translate(22 5) scale(0.82) rotate(${fix((beat % 2 ? 7 : -7) * (1 - 2 * eased))})`,
    );
  };
  // The wheel rests at idle; the timeline itself carries the schedule.
  place(0);
  return { root };
}

// Orchestration pipeline: brass stage wheels joined by conduits. A wheel turns
// while a loop is active at its stage, and beads ride every conduit that a
// live loop has already passed through.
export interface PipelineStage {
  id: string;
  title: string;
  sub: string;
  tone: string;
  active: boolean;
  count: number;
}
export function pipelineDiagram(
  stages: PipelineStage[],
  reached: number,
  onPick: (id: string) => void,
): Mechanism {
  const root = svg("svg", {
    class: "dia pipeline",
    viewBox: "0 0 1000 150",
    role: "group",
    "aria-label": `Stage pipeline: ${stages.map(({ title }) => title).join(", then ")}`,
  });
  const pitch = stages.length > 1 ? 840 / (stages.length - 1) : 0;
  const x = (index: number) => fix(80 + index * pitch);
  const pipes = svg("g");
  const beads = svg("g", { "aria-hidden": "true" });
  const runs: { from: number; to: number }[] = [];
  const wheels: { cog: SVGElement; at: number; turns: boolean }[] = [];
  stages.forEach((stage, index) => {
    if (index) {
      const live = index <= reached;
      const d = `M${x(index - 1) + 34} 70H${x(index) - 34}`;
      pipes.append(
        svg("path", { d, class: "duct-case" }),
        svg("path", { d, class: `duct ${live ? "" : "is-still"}` }),
      );
      if (live) runs.push({ from: x(index - 1) + 34, to: x(index) - 34 });
    }
  });
  for (let bead = 0; bead < runs.length * 2; bead += 1)
    beads.append(svg("circle", { r: 3.4, cy: 70, class: "bead" }));
  root.append(pipes, beads);
  stages.forEach((stage, index) => {
    const group = hotspot(
      `${stage.title}. ${stage.sub}`,
      () => onPick(stage.id),
      `hop stage-wheel ${stage.tone}`,
    );
    const cog = svg("path", {
      d: gearPath(16, 3.5, 21),
      class: "cog",
      "fill-rule": "evenodd",
    });
    group.append(
      cog,
      svg("circle", { cx: x(index), cy: 70, r: 20, class: "slab" }),
      svg("circle", { cx: x(index), cy: 70, r: 15, class: "glow-ring" }),
      svg(
        "text",
        { x: x(index), y: 75, class: "wheel-count", "text-anchor": "middle" },
        stage.count ? String(stage.count) : "·",
      ),
      svg(
        "text",
        { x: x(index), y: 22, class: "node-title", "text-anchor": "middle" },
        stage.title,
      ),
      svg(
        "text",
        {
          x: x(index),
          y: 124,
          class: `node-status ${stage.tone}`,
          "text-anchor": "middle",
        },
        stage.sub,
      ),
    );
    wheels.push({ cog, at: x(index), turns: stage.active });
    root.append(group);
  });
  const place = (t: number) => {
    wheels.forEach(({ cog, at, turns }, index) => {
      // Neighbouring wheels counter-rotate, as meshed gears would.
      const angle = turns ? t * 40 * (index % 2 ? -1 : 1) : index * 11.25;
      cog.setAttribute(
        "transform",
        `translate(${at} 70) rotate(${fix(angle)})`,
      );
    });
    runs.forEach(({ from, to }, index) => {
      for (let bead = 0; bead < 2; bead += 1) {
        const span = to - from;
        beads.children[index * 2 + bead].setAttribute(
          "cx",
          String(fix(from + ((t * 46 + (bead * span) / 2) % span))),
        );
      }
    });
  };
  place(0);
  // Only a loop in flight turns a wheel or moves a bead.
  const moving = wheels.some(({ turns }) => turns) || runs.length > 0;
  return moving ? { root, tick: (_dt, t) => place(t) } : { root };
}
