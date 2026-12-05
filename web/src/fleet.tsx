import type { Snapshot } from './api';

/** Only explicit positive launch arguments are evidence; never infer preset defaults. */
export function launchContext(args?: string[]): number | undefined {
  let result: number | undefined;
  for (let i = 0; i < (args?.length ?? 0); i++) {
    const arg = args![i];
    let value: string;
    if (arg === '--ctx-size' || arg === '-c') value = args![++i] ?? '';
    else if (arg.startsWith('--ctx-size=')) value = arg.slice('--ctx-size='.length);
    else continue;
    const number = /^\d+$/.test(value) ? Number(value) : NaN;
    result = Number.isSafeInteger(number) && number > 0 ? number : undefined;
  }
  return result;
}

export function contextTokens(tokens: number): string {
  return `${tokens % 1024 === 0 ? `${tokens / 1024}K` : tokens.toLocaleString('en-US')} tokens`;
}

export function fleetModel(env: Snapshot) {
  const active = env.server === 'ready' ? env.active : null;
  const launch = env.runner?.launch;
  return {
    model: active ? env.models.find(model => model.id === active.model)?.path ?? active.model : 'None',
    context: active && launch?.model === active.model && launch.version === active.version
      ? launchContext(launch.args) : undefined,
  };
}

export function FleetEnvironment({ env, stale }: { env: Snapshot; stale: boolean }) {
  const { model, context } = fleetModel(env);
  const cached = stale ? ' (cached)' : '';
  return <span class="fleet-environment">
    <span class="fleet-environment-name" title={`Environment: ${env.environment} · Service: ${env.service}`}>Environment: {env.environment}{cached}</span>
    <span>Container: {env.container}{cached}</span>
    <span class={`fleet-server-state${!stale && env.server === 'ready' ? ' fleet-server-ready' : ''}`}>llama.cpp server: {env.server}{cached}</span>
    <span class="fleet-model" title={`Loaded model: ${model}${cached}`}>Model: {model}{cached}</span>
    <span class="fleet-context" title={`Configured launch context: ${context === undefined ? 'unknown' : `${context.toLocaleString('en-US')} tokens`}${cached}; not observed runtime capacity`}>Context (launch): {context === undefined ? 'Unknown' : contextTokens(context)}{cached}</span>
  </span>;
}
