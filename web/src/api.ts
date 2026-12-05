export interface Operation {
  id: string;
  action: string;
  state: string;
  error: string | null;
  request_id?: string;
  node_id?: string;
}

export interface Snapshot {
  node: string;
  environment: string;
  project: string;
  service: string;
  version: string;
  model: string;
  requested: Selection | null;
  active: Selection | null;
  versions: string[];
  models: { id: string; path: string; size: number; files: string[] }[];
  inventory_error: string | null;
  container: string;
  server: string;
  busy: boolean;
  error: string | null;
  runner: {
    pid: number | null;
    generation: number;
    diagnostics: string;
    launch: { model: string; version: string; args?: string[] } | null;
  } | null;
  operation: Operation | null;
}

export interface Project {
  id: string;
  project_name: string;
  compose_file: string;
  services: string[];
  busy: boolean;
  operation: Operation | null;
}

export type MetricAvailability = 'available' | 'unavailable' | 'unsupported';

export interface CpuMetrics {
  status: MetricAvailability;
  usage_percent: number | null;
  logical_cores: number | null;
  error?: string | null;
}

export interface MemoryMetrics {
  status: MetricAvailability;
  used_bytes: number | null;
  total_bytes: number | null;
  error?: string | null;
}

export interface GpuDeviceMetrics {
  uuid: string;
  index: number;
  name: string;
  status: MetricAvailability;
  utilization_percent: number | null;
  vram_used_bytes: number | null;
  vram_total_bytes: number | null;
  error?: string | null;
}

export interface GpuSectionMetrics {
  status: MetricAvailability;
  devices: GpuDeviceMetrics[];
  error?: string | null;
}

export interface HostMetrics {
  status: MetricAvailability;
  sampled_at: number | null;
  cpu: CpuMetrics;
  memory: MemoryMetrics;
  gpus: GpuSectionMetrics;
}

export interface LocalSnapshot {
  node: string;
  api_version?: string;
  node_id?: string;
  boot_id?: string;
  revision?: number;
  observed_at?: number;
  metrics?: HostMetrics;
  projects: Project[];
  environments: Snapshot[];
}

export interface Selection {
  version: string;
  model: string;
}

export type PeerStatus = 'probing' | 'online' | 'offline' | 'incompatible' | 'conflict';

export interface NodeSummary {
  node_id: string;
  name: string;
  api_version: string;
  is_local: boolean;
  status: PeerStatus;
  stale: boolean;
  last_seen: number | null;
  endpoint: string | null;
  error: string | null;
}

export interface NodesResponse {
  local_node_id: string;
  boot_id: string;
  revision: number;
  nodes: NodeSummary[];
}

export interface PeerSnapshotResponse {
  node_id: string;
  name: string;
  is_local: boolean;
  status: PeerStatus;
  stale: boolean;
  last_seen: number | null;
  error: string | null;
  snapshot: LocalSnapshot | null;
}

export interface SseEvent {
  event: string;
  boot_id: string;
  revision: number;
  node_id: string;
  resource_id?: string;
  operation_id?: string;
}

/** Structured HTTP error returned by the localbyte API. */
export class ApiRequestError extends Error {
  status: number;
  code?: string;

  constructor(message: string, status: number, code?: string) {
    super(message);
    this.name = 'ApiRequestError';
    this.status = status;
    this.code = code;
  }
}

/** Generate an RFC 4122 v4 UUID using crypto.getRandomValues (safe on plain HTTP LAN origins). */
export function createRequestId(): string {
  const bytes = new Uint8Array(16);
  globalThis.crypto.getRandomValues(bytes);
  bytes[6] = (bytes[6] & 0x0f) | 0x40;
  bytes[8] = (bytes[8] & 0x3f) | 0x80;
  const hex = Array.from(bytes, b => b.toString(16).padStart(2, '0')).join('');
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}

export function controlPath(project: string, action: 'start' | 'stop', service?: string): string {
  return `/api/v1/local/projects/${encodeURIComponent(project)}${service === undefined ? '' : `/services/${encodeURIComponent(service)}`}/${action}`;
}

export function actionPath(environment: string, action: 'start' | 'stop'): string {
  return `/api/v1/local/environments/${encodeURIComponent(environment)}/${action}`;
}

export function nodeSnapshotPath(nodeId: string): string {
  return `/api/v1/nodes/${encodeURIComponent(nodeId)}/snapshot`;
}

export function nodeActionPath(nodeId: string, envId: string, action: 'start' | 'stop'): string {
  return `/api/v1/nodes/${encodeURIComponent(nodeId)}/environments/${encodeURIComponent(envId)}/${action}`;
}

export function nodeControlPath(
  nodeId: string,
  projectId: string,
  action: 'start' | 'stop',
  service?: string,
): string {
  return `/api/v1/nodes/${encodeURIComponent(nodeId)}/projects/${encodeURIComponent(projectId)}${service === undefined ? '' : `/services/${encodeURIComponent(service)}`}/${action}`;
}

export function nodeOperationPath(nodeId: string, opId: string): string {
  return `/api/v1/nodes/${encodeURIComponent(nodeId)}/operations/${encodeURIComponent(opId)}`;
}

export function nodeRequestPath(nodeId: string, requestId: string): string {
  return `/api/v1/nodes/${encodeURIComponent(nodeId)}/requests/${encodeURIComponent(requestId)}`;
}

/** Issue a single non-retried API request, attaching guard headers and request_id on mutations. */
export async function request<T>(
  path: string,
  mutate = false,
  fetcher: typeof fetch = fetch,
  selection?: Selection,
  requestId?: string,
): Promise<T> {
  const payload: Record<string, unknown> = selection ? { ...selection } : {};
  if (requestId !== undefined) {
    payload.request_id = requestId;
  }
  const response = await fetcher(
    path,
    mutate
      ? {
          method: 'POST',
          headers: { 'Content-Type': 'application/json', 'X-Localbyte-Request': '1' },
          body: JSON.stringify(payload),
        }
      : { cache: 'no-store' },
  );
  let data: unknown;
  try {
    data = await response.json();
  } catch (err) {
    if (response.ok) throw err;
  }
  if (!response.ok) {
    const record = data && typeof data === 'object' ? (data as Record<string, unknown>) : undefined;
    const message =
      typeof record?.error === 'string' && record.error.length > 0
        ? record.error
        : `HTTP ${response.status}`;
    const code = typeof record?.code === 'string' ? record.code : undefined;
    throw new ApiRequestError(message, response.status, code);
  }
  return data as T;
}
