export interface Operation { id: string; action: string; state: string; error: string | null }
export interface Snapshot {
  node: string; environment: string; project: string; service: string; version: string; model: string;
  requested: Selection | null; active: Selection | null;
  versions: string[]; models: { id: string; path: string; size: number; files: string[] }[];
  inventory_error: string | null;
  container: string; server: string; busy: boolean; error: string | null;
  runner: { pid: number | null; generation: number; diagnostics: string; launch: { model: string; version: string } | null } | null;
  operation: Operation | null;
}
export interface Project { id: string; project_name: string; compose_file: string; services: string[]; busy: boolean; operation: Operation | null }
export interface LocalSnapshot { node: string; projects: Project[]; environments: Snapshot[] }
export function controlPath(project: string, action: 'start' | 'stop', service?: string): string {
  return `/api/v1/local/projects/${encodeURIComponent(project)}${service === undefined ? '' : `/services/${encodeURIComponent(service)}`}/${action}`;
}
export interface Selection { version: string; model: string }
export async function request<T>(path: string, mutate = false, fetcher: typeof fetch = fetch, selection?: Selection): Promise<T> {
  const response = await fetcher(path, mutate ? {
    method: 'POST', headers: { 'Content-Type': 'application/json', 'X-Localbyte-Request': '1' }, body: JSON.stringify(selection ?? {}),
  } : { cache: 'no-store' });
  const data = await response.json();
  if (!response.ok) throw new Error(data.error ?? `HTTP ${response.status}`);
  return data as T;
}
export function actionPath(environment: string, action: 'start' | 'stop'): string {
  return `/api/v1/local/environments/${encodeURIComponent(environment)}/${action}`;
}
