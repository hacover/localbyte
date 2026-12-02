import { controlPath, nodeControlPath, type Project } from './api';

export function ContainerControls({
  project,
  service,
  nodeId,
  busy,
  onAction,
}: {
  project: Project;
  service?: string;
  nodeId?: string;
  busy: boolean;
  onAction: (path: string) => void;
}) {
  const target =
    service === undefined
      ? `project ${project.id} (${project.project_name})`
      : `service ${service} in project ${project.id}`;
  const pathFor = (action: 'start' | 'stop') =>
    nodeId !== undefined
      ? nodeControlPath(nodeId, project.id, action, service)
      : controlPath(project.id, action, service);
  return (
    <div>
      <button disabled={busy} onClick={() => onAction(pathFor('start'))}>
        Start containers: {target}
      </button>
      <button disabled={busy} onClick={() => onAction(pathFor('stop'))}>
        Stop containers: {target} (preserve)
      </button>
    </div>
  );
}
