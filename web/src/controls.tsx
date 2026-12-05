import { controlPath, nodeControlPath, type Project } from './api';

export function ContainerControls({
  project,
  service,
  nodeId,
  nodeLabel,
  busy,
  onAction,
}: {
  project: Project;
  service?: string;
  nodeId?: string;
  nodeLabel?: string;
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
    <div class="container-actions" role="group" aria-label={`Container controls for ${target}${nodeId ? ` on node ${nodeId}` : ''}`}>
      <button disabled={busy} onClick={() => onAction(pathFor('start'))}>
        {service === undefined ? 'Start all project containers' : 'Start service container'}
      </button>
      <button class="stop-button" disabled={busy} onClick={() => {
        if (service === undefined && !window.confirm(`Stop ALL Compose services in project ${project.id} (${project.project_name}) on ${nodeLabel ?? nodeId ?? 'local node'}? Owned inference servers stop first. Containers are preserved.`)) return;
        onAction(pathFor('stop'));
      }}>
        {service === undefined ? 'Stop all project containers' : 'Stop service container'}
      </button>
    </div>
  );
}
