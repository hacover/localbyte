import { controlPath, type Project } from './api';
export function ContainerControls({ project, service, busy, onAction }: { project: Project; service?: string; busy: boolean; onAction: (path: string) => void }) {
  const target = service === undefined ? `project ${project.id} (${project.project_name})` : `service ${service} in project ${project.id}`;
  return <div>
    <button disabled={busy} onClick={() => onAction(controlPath(project.id, 'start', service))}>Start containers: {target}</button>
    <button disabled={busy} onClick={() => onAction(controlPath(project.id, 'stop', service))}>Stop containers: {target} (preserve)</button>
  </div>;
}
