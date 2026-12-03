export class Vector3 {
  constructor(x?: number, y?: number, z?: number, changed?: () => void);
  x: number;
  y: number;
  z: number;
  set(x: number, y: number, z: number): this;
}

export class Object3D {
  readonly id: number;
  readonly children: readonly Object3D[];
  readonly parent: Object3D | null;
  readonly position: Vector3;
  readonly rotation: Vector3;
  readonly scale: Vector3;
  visible: boolean;
  add(...objects: Object3D[]): this;
  remove(...objects: Object3D[]): this;
  dispose(): void;
}

export class Group extends Object3D {}
export class Scene extends Object3D {}

type Dimensions = readonly [number, number, number];
type Segments = readonly [number, number];
export class BoxGeometry {
  constructor(width?: number, height?: number, depth?: number);
  readonly kind: 0;
  readonly dimensions: Dimensions;
}
export class PlaneGeometry {
  constructor(width?: number, height?: number, widthSegments?: number, heightSegments?: number);
  readonly kind: 1;
  readonly dimensions: Dimensions;
  readonly segments: Segments;
}
export class SphereGeometry {
  constructor(radius?: number, widthSegments?: number, heightSegments?: number);
  readonly kind: 2;
  readonly dimensions: Dimensions;
  readonly segments: Segments;
}
export type Geometry = BoxGeometry | PlaneGeometry | SphereGeometry;
export class MeshBasicMaterial {
  constructor(options?: { color?: number });
  color: number;
}
export class Mesh extends Object3D {
  constructor(geometry: Geometry, material: MeshBasicMaterial);
  geometry: Geometry;
  material: MeshBasicMaterial;
}

export interface ViewOffset {
  enabled: boolean;
  fullWidth: number;
  fullHeight: number;
  offsetX: number;
  offsetY: number;
  width: number;
  height: number;
}
export class PerspectiveCamera extends Object3D {
  constructor(fov?: number, aspect?: number, near?: number, far?: number);
  fov: number;
  aspect: number;
  near: number;
  far: number;
  zoom: number;
  filmGauge: number;
  filmOffset: number;
  view: ViewOffset | null;
  readonly up: Vector3;
  readonly projectionMatrix: { elements: number[] };
  readonly projectionMatrixInverse: { elements: number[] };
  getFilmWidth(): number;
  getFilmHeight(): number;
  getFocalLength(): number;
  getEffectiveFOV(): number;
  setFocalLength(focalLength: number): void;
  setViewOffset(fullWidth: number, fullHeight: number, offsetX: number, offsetY: number, width: number, height: number): void;
  clearViewOffset(): void;
  updateProjectionMatrix(): this;
  lookAt(x: number, y: number, z: number): this;
  lookAt(target: Pick<Vector3, 'x' | 'y' | 'z'>): this;
}

export class CommandBridge {
  encode(scene: Scene): { bytes: Uint8Array; commit(): void };
}

export interface ParticleEmitter {
  count: number;
  origin?: readonly [number, number, number];
  lifetime?: number;
  radius?: number;
  color?: readonly [number, number, number];
}

export class WebGPURenderer<C extends HTMLCanvasElement | OffscreenCanvas = HTMLCanvasElement> {
  constructor(options?: { canvas?: C });
  readonly domElement: C;
  readonly bridge: CommandBridge;
  readonly deviceLost: boolean;
  init(): Promise<this>;
  recover(): Promise<this>;
  setSize(width: number, height: number): void;
  render(scene: Scene, camera: PerspectiveCamera): void;
  setParticleEmitter(emitter: ParticleEmitter | null): void;
  setParticleTime(seconds: number): void;
  setAnimationLoop(callback: ((time: number) => void) | null): void;
  dispose(): void;
}

type Locale = 'en' | 'ja' | 'zh-CN';
type Invoke = (command: string, args: Record<string, unknown>) => Promise<unknown>;
interface NativeOptions {
  invoke: Invoke;
  locale?: Locale;
}
export interface PickHit {
  entity: number;
  page: number;
  triangle: number;
  distance: number;
}
export type PickState =
  | { status: 'pending'; token?: string }
  | { status: 'incomplete' | 'exact' | 'stale'; hit: PickHit | null; token: string; unresolved_distance: number | null }
  | { status: 'error'; error: unknown };
export function bindNativePicking(element: HTMLElement, options: NativeOptions & {
  documentId: string;
  rayForPointer(event: MouseEvent): { origin: Dimensions; direction: Dimensions } | null | undefined;
  onState?(state: PickState): void;
  statusElement?: HTMLElement;
}): { invalidate(): void; dispose(): void };

export interface AssetBatchStatus {
  job: string;
  mode: string;
  status: 'paused' | 'running' | 'pausing' | 'complete' | 'failed';
  completed_pages: number;
  total_pages: number;
  vertices: string;
  triangles: string;
  area: number;
  error: string | null;
  required_bytes: string | null;
}
export function bindNativeAssetBatch(options: NativeOptions & {
  documentId: string;
  job: string;
  progressElement?: HTMLProgressElement;
  statusElement?: HTMLElement;
  pauseButton?: HTMLButtonElement;
  resumeButton?: HTMLButtonElement;
  releaseButton?: HTMLButtonElement;
  onRelease?(): void;
  onState?(state: AssetBatchStatus): void;
  onError?(error: unknown): void;
}): { pause(): Promise<void>; resume(): Promise<void>; dispose(): void };

interface JobsOptions extends NativeOptions {
  root: HTMLElement;
  registration?: boolean;
}
interface PanelOptions extends NativeOptions {
  panel: string;
  button: HTMLButtonElement;
  error: HTMLElement;
  floating?: boolean;
}
export function mountNativeAssetJobs(options: JobsOptions & {
  onRegistrationBusy?(busy: boolean): void;
}): Promise<() => void>;
export function mountDockableNativeAssetJobs(options: JobsOptions & PanelOptions): Promise<void>;
export function mountWorkspacePanel(options: PanelOptions & {
  content: HTMLElement;
  onDock?(): void | Promise<void>;
  onFloat?(): void | Promise<void>;
}): Promise<void>;
