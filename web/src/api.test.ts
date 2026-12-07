import test from 'node:test';
import assert from 'node:assert/strict';
import {
  request,
  actionPath,
  controlPath,
  ApiRequestError,
  createRequestId,
  nodeSnapshotPath,
  nodeActionPath,
  nodeControlPath,
  nodeOperationPath,
  nodeRequestPath,
  type Snapshot,
  type Project,
  type HostMetrics,
} from './api';
import { ContainerControls } from './controls';
import { SelectionControls } from './selection';
import { subscribeEvents } from './events';
import { MetricsPanel, formatSampledAt } from './metrics';
import { createSubmissionGuard, currentEnvironmentError, isOperationActive, OperationStatus } from './operation';
import { toChildArray, type VNode } from 'preact';

test('switch posts selected IDs literally once, never executable or filesystem input', async () => {
  const selection = { version: 'installed', model: 'opaque-hash' };
  let calls = 0;
  await request('/start', true, async (_, init) => {
    calls++;
    assert.deepEqual(JSON.parse(String(init?.body)), selection);
    return new Response('{}');
  }, selection);
  assert.equal(calls, 1);
});
test('selectors label runtime presets and models, use IDs and disable while busy', () => {
  const snapshot = { versions: ['a', 'b'], models: [{ id: 'opaque', path: 'split-00001-of-00002.gguf', files: ['one', 'two'], size: 2 }] } as Snapshot;
  let selected = '';
  for (const busy of [false, true]) {
    const tree = SelectionControls({ snapshot, version: 'b', model: 'opaque', busy, onVersion: id => { selected = id; }, onModel: id => { selected = id; } });
    const nodes: VNode<Record<string, unknown>>[] = [];
    function walk(node: unknown) {
      if (!node || typeof node !== 'object' || !('props' in node)) return;
      const n = node as VNode<Record<string, unknown>>; nodes.push(n);
      for (const child of toChildArray(n.props.children as never)) walk(child);
    }
    walk(tree);
    assert.match(collectText(tree), /Runtime preset/);
    assert.doesNotMatch(collectText(tree), /Launch configuration|not a software version|Selected for next launch|Selected model:/);
    const selects = nodes.filter(n => n.type === 'select');
    assert.equal(selects.length, 2);
    assert.ok(selects.every(n => n.props.disabled === busy));
    assert.deepEqual(selects.map(n => n.props['aria-label']), ['Runtime preset', 'Model']);
    assert.equal(selects[1].props.title, 'split-00001-of-00002.gguf');
    assert.equal(selects[0].props.value, 'b');
    assert.equal(selects[1].props.value, 'opaque');
    assert.ok(nodes.some(n => n.type === 'option' && n.props.value === 'opaque'));
    const change = selects[1].props.onChange as (e: unknown) => void;
    change({ currentTarget: { value: 'opaque' } });
    assert.equal(selected, 'opaque');
  }
});
test('mutation uses only configured ID, JSON and browser guard header', async () => {
  let calls = 0;
  const fetcher: typeof fetch = async (path, init) => {
    calls++;
    assert.equal(path, '/api/v1/local/environments/a%2Fb/start');
    assert.equal(init?.method, 'POST');
    assert.deepEqual(init?.headers, { 'Content-Type': 'application/json', 'X-Localbyte-Request': '1' });
    assert.equal(init?.body, '{}');
    return new Response(JSON.stringify({ error: 'environment busy' }), { status: 409 });
  };
  await assert.rejects(request(actionPath('a/b', 'start'), true, fetcher), /environment busy/);
  assert.equal(calls, 1, 'never retry uncertain mutations');
});
test('container controls identify project/service, encode IDs, disable conflicts and submit no launch input', async () => {
  const project = { id: 'one', project_name: 'compose-one' } as Project;
  for (const service of [undefined, 'service-a']) {
    let path = '';
    const tree = ContainerControls({ project, service, busy: true, onAction: value => { path = value; } });
    const buttons = toChildArray(tree.props.children) as VNode<Record<string, unknown>>[];
    assert.equal(buttons.length, 2);
    assert.ok(buttons.every(b => b.props.disabled === true));
    assert.match(String(tree.props['aria-label']), /project one/);
    if (service) assert.match(String(tree.props['aria-label']), /service-a/);
    const previousWindow = globalThis.window;
    const prompts: string[] = [];
    globalThis.window = { confirm: (message: string) => { prompts.push(message); return true; } } as unknown as Window & typeof globalThis;
    try { (buttons[1].props.onClick as () => void)(); } finally { globalThis.window = previousWindow; }
    if (!service) assert.match(prompts[0], /Stop ALL Compose services in project one/);
    else assert.deepEqual(prompts, []);
    assert.equal(path, controlPath('one', 'stop', service));
    await request(path, true, async (_, init) => { assert.equal(init?.body, '{}'); return new Response('{}'); });
  }
  assert.equal(controlPath('a/b', 'start', 'c d'), '/api/v1/local/projects/a%2Fb/services/c%20d/start');
});
test('project-wide stop review is scoped and cancellation never calls the action', () => {
  const previousWindow = globalThis.window;
  const prompts: string[] = [];
  let accepted = false;
  const paths: string[] = [];
  globalThis.window = { confirm: (message: string) => { prompts.push(message); return accepted; } } as unknown as Window & typeof globalThis;
  try {
    const tree = ContainerControls({ project: { id: 'llama', project_name: 'compose-llama' } as Project,
      nodeId: 'original-node', nodeLabel: 'Original host (Peer)', busy: false, onAction: path => paths.push(path) });
    const stop = (toChildArray(tree.props.children) as VNode<Record<string, unknown>>[])[1];
    (stop.props.onClick as () => void)();
    assert.deepEqual(paths, []);
    assert.match(prompts[0], /ALL Compose services.*project llama \(compose-llama\).*Original host \(Peer\)/);
    accepted = true;
    (stop.props.onClick as () => void)();
    assert.deepEqual(paths, [nodeControlPath('original-node', 'llama', 'stop')]);
  } finally { globalThis.window = previousWindow; }
});
test('snapshot read returns status and disables cache', async () => {
  const data = await request('/snapshot', false, async (_, init) => {
    assert.equal(init?.cache, 'no-store');
    return new Response(JSON.stringify({ server: 'ready' }));
  });
  assert.deepEqual(data, { server: 'ready' });
});

test('createRequestId generates valid distinct RFC 4122 v4 UUIDs', () => {
  const uuidV4 = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
  const first = createRequestId();
  const second = createRequestId();
  assert.match(first, uuidV4);
  assert.match(second, uuidV4);
  assert.notEqual(first, second);
});

test('node-scoped path helpers encode every path segment', () => {
  assert.equal(nodeSnapshotPath('node/1'), '/api/v1/nodes/node%2F1/snapshot');
  assert.equal(nodeActionPath('node/1', 'env a', 'start'), '/api/v1/nodes/node%2F1/environments/env%20a/start');
  assert.equal(nodeControlPath('node/1', 'proj/b', 'stop'), '/api/v1/nodes/node%2F1/projects/proj%2Fb/stop');
  assert.equal(
    nodeControlPath('node/1', 'proj/b', 'start', 'svc c'),
    '/api/v1/nodes/node%2F1/projects/proj%2Fb/services/svc%20c/start',
  );
  assert.equal(nodeOperationPath('node/1', 'op/1'), '/api/v1/nodes/node%2F1/operations/op%2F1');
  assert.equal(nodeRequestPath('node/1', 'req 1'), '/api/v1/nodes/node%2F1/requests/req%201');
});

test('request attaches request_id, parses ApiRequestError status/code, and never retries on 503/504', async () => {
  const reqId = createRequestId();
  let calls = 0;
  await request(
    nodeActionPath('n1', 'env1', 'start'),
    true,
    async (_, init) => {
      calls++;
      assert.deepEqual(JSON.parse(String(init?.body)), {
        version: 'v1',
        model: 'm1',
        request_id: reqId,
      });
      return new Response('{}', { status: 202 });
    },
    { version: 'v1', model: 'm1' },
    reqId,
  );
  assert.equal(calls, 1);

  for (const [status, code, msg] of [
    [503, 'peer_offline', 'peer is offline'],
    [504, 'peer_timeout_uncertain', 'peer timed out'],
  ] as const) {
    let errorCalls = 0;
    await assert.rejects(
      request(
        nodeActionPath('n1', 'env1', 'stop'),
        true,
        async () => {
          errorCalls++;
          return new Response(JSON.stringify({ error: msg, code }), { status });
        },
        undefined,
        reqId,
      ),
      err => {
        assert.ok(err instanceof ApiRequestError);
        assert.equal(err.status, status);
        assert.equal(err.code, code);
        assert.equal(err.message, msg);
        return true;
      },
    );
    assert.equal(errorCalls, 1, `must not retry HTTP ${status}`);
  }
});

test('ContainerControls uses nodeControlPath when nodeId is set and disables when busy', () => {
  const project = { id: 'p/1', project_name: 'compose-p1' } as Project;
  let capturedPath = '';
  const tree = ContainerControls({
    nodeId: 'peer/1',
    project,
    service: 'svc a',
    busy: true,
    onAction: p => {
      capturedPath = p;
    },
  });
  const buttons = toChildArray(tree.props.children) as VNode<Record<string, unknown>>[];
  assert.equal(buttons.length, 2);
  assert.ok(buttons.every(b => b.props.disabled === true));
  (buttons[0].props.onClick as () => void)();
  assert.equal(capturedPath, nodeControlPath('peer/1', 'p/1', 'start', 'svc a'));
});

test('subscribeEvents implements subscribe-then-fetch, handles boot_id/resync_required, and coalesces resyncs', async () => {
  class FakeEventSource {
    static latest: FakeEventSource | null = null;
    url: string;
    closed = false;
    listeners = new Map<string, Array<(e: { data?: string }) => void>>();

    constructor(url: string) {
      this.url = url;
      FakeEventSource.latest = this;
    }
    addEventListener(type: string, listener: (e: { data?: string }) => void) {
      const list = this.listeners.get(type) ?? [];
      list.push(listener);
      this.listeners.set(type, list);
    }
    emit(type: string, payload?: unknown) {
      const event = payload === undefined ? {} : { data: JSON.stringify(payload) };
      for (const listener of this.listeners.get(type) ?? []) {
        listener(event);
      }
    }
    close() {
      this.closed = true;
    }
  }

  let resyncCount = 0;
  let releaseFirstResync!: () => void;
  const firstResyncGate = new Promise<void>(resolve => {
    releaseFirstResync = resolve;
  });
  const connections: boolean[] = [];

  const unsubscribe = subscribeEvents(
    '/api/v1/events',
    {
      onResync: async () => {
        resyncCount++;
        if (resyncCount === 1) {
          await firstResyncGate;
        }
      },
      onConnection: connected => {
        connections.push(connected);
      },
    },
    FakeEventSource as unknown as typeof EventSource,
  );

  const source = FakeEventSource.latest!;
  assert.equal(source.url, '/api/v1/events');
  // Subscribe-then-fetch: initial resync started immediately while listeners are attached.
  assert.equal(resyncCount, 1);

  // Two invalidation events arrive while initial resync is in flight -> coalesced into one follow-up.
  source.emit('snapshot_changed', { event: 'snapshot_changed', boot_id: 'b1', revision: 1, node_id: 'n1' });
  source.emit('operation_changed', { event: 'operation_changed', boot_id: 'b1', revision: 2, node_id: 'n1' });

  releaseFirstResync();
  await new Promise(resolve => setTimeout(resolve, 0));
  assert.equal(resyncCount, 2, 'concurrent invalidations should coalesce into a single follow-up resync');

  // boot_id change triggers resync.
  source.emit('snapshot_changed', { event: 'snapshot_changed', boot_id: 'b2', revision: 1, node_id: 'n1' });
  await new Promise(resolve => setTimeout(resolve, 0));
  assert.equal(resyncCount, 3);

  // resync_required triggers resync.
  source.emit('resync_required', { event: 'resync_required', boot_id: 'b2', revision: 2, node_id: 'n1' });
  await new Promise(resolve => setTimeout(resolve, 0));
  assert.equal(resyncCount, 4);

  // Connection error followed by open triggers reconnect resync.
  source.emit('open');
  source.emit('error');
  source.emit('open');
  await new Promise(resolve => setTimeout(resolve, 0));
  assert.deepEqual(connections, [true, false, true]);
  assert.equal(resyncCount, 5);

  unsubscribe();
  assert.equal(source.closed, true);
  source.emit('snapshot_changed', { event: 'snapshot_changed', boot_id: 'b3', revision: 1, node_id: 'n1' });
  await new Promise(resolve => setTimeout(resolve, 0));
  assert.equal(resyncCount, 5);
});

function collectText(node: unknown): string {
  if (node === null || node === undefined || typeof node === 'boolean') return '';
  if (typeof node === 'string' || typeof node === 'number') return String(node);
  if (Array.isArray(node)) return node.map(collectText).join('');
  if (typeof node === 'object' && 'props' in node) {
    const vnode = node as VNode<Record<string, unknown>>;
    return toChildArray(vnode.props.children as never).map(collectText).join('');
  }
  return '';
}

function collectNodes(node: unknown, out: VNode<Record<string, unknown>>[] = []) {
  if (!node || typeof node !== 'object' || !('props' in node)) return out;
  const vnode = node as VNode<Record<string, unknown>>;
  out.push(vnode);
  for (const child of toChildArray(vnode.props.children as never)) {
    collectNodes(child, out);
  }
  return out;
}

test('MetricsPanel renders available CPU, RAM, and multiple GPUs keyed by UUID with % / GiB units and sample timestamp', () => {
  const sampledAt = 1_700_000_000;
  const gib = 1024 ** 3;
  const mib = 1024 ** 2;
  const metrics: HostMetrics = {
    status: 'available',
    sampled_at: sampledAt,
    cpu: { status: 'available', usage_percent: 37.5, logical_cores: 16, error: null },
    memory: { status: 'available', used_bytes: 8 * gib, total_bytes: 32 * gib, error: null },
    gpus: {
      status: 'available',
      devices: [
        {
          uuid: 'GPU-1111',
          index: 0,
          name: 'RTX 4090',
          status: 'available',
          utilization_percent: 65,
          vram_used_bytes: 12 * gib,
          vram_total_bytes: 24 * gib,
          error: null,
        },
        {
          uuid: 'GPU-2222',
          index: 1,
          name: 'RTX 3090',
          status: 'available',
          utilization_percent: 10,
          vram_used_bytes: 512 * mib,
          vram_total_bytes: 24 * gib,
          error: null,
        },
      ],
      error: null,
    },
  };

  const tree = MetricsPanel({ metrics, stale: false, nodeStatus: 'online', now: sampledAt * 1000 });
  const text = collectText(tree);
  const nodes = collectNodes(tree);
  const gpuItems = nodes.filter(
    n => typeof n.props.class === 'string' && n.props.class.split(' ').includes('gpu-item'),
  );

  assert.equal(gpuItems.length, 2);
  assert.deepEqual(
    gpuItems.map(n => n.key),
    ['GPU-1111', 'GPU-2222'],
  );
  assert.match(text, /Host resources — all processes on this node/);
  assert.ok(text.includes(formatSampledAt(sampledAt)));
  assert.match(text, /37\.5%/);
  assert.match(text, /16 logical cores/);
  assert.match(text, /25\.0%/);
  assert.match(text, /8\.0 GiB \/ 32\.0 GiB used/);
  assert.equal(nodes.filter(n => n.props.class === 'metric-value').length, 6);
  assert.match(text, /GPU 0: RTX 4090/);
  assert.match(text, /UUID GPU-1111/);
  assert.match(text, /65%/);
  assert.match(text, /12\.0 GiB \/ 24\.0 GiB used/);
  assert.match(text, /50\.0%/);
  assert.match(text, /GPU 1: RTX 3090/);
  assert.match(text, /UUID GPU-2222/);
  assert.match(text, /10%/);
  assert.match(text, /512\.0 MiB \/ 24\.0 GiB used/);
  assert.match(text, /2\.1%/);
  assert.doesNotMatch(text, /\bSTALE\b/);
  assert.match(text, /Compute busy/);
  assert.match(text, /Memory used/);
  assert.doesNotMatch(text, /Collection begins|Dots = measured|Memory: solid/);
  const meters = nodes.filter(n => n.props.role === 'meter');
  assert.equal(meters.length, 6);
  assert.deepEqual(meters.map(n => n.props['aria-valuenow']), [37.5, 25, 65, 50, 10, 100 * 512 * mib / (24 * gib)]);
  for (const meter of meters) {
    assert.equal(meter.props['aria-valuemin'], 0);
    assert.equal(meter.props['aria-valuemax'], 100);
    assert.match(String(meter.props['aria-label']), /latest sample/);
    assert.match(String(meter.props['aria-valuetext']), /% (busy|used)/);
    assert.equal(meter.props.tabIndex, undefined); // Read-only, not a keyboard control.
    const fill = collectNodes(meter).find(n => n.props.class === 'usage-meter-fill')!;
    assert.deepEqual(fill.props.style, { width: `${meter.props['aria-valuenow']}%` });
  }
  assert.match(String(meters[2].props['aria-label']), /GPU-1111/);
  assert.match(String(meters[4].props['aria-label']), /GPU-2222/);
});

test('MetricsPanel renders explicit Unavailable / Unsupported without 0% or 0.0 GiB for CPU warmup, missing NVML, and per-GPU failure', () => {
  const warmupAndNoNvml: HostMetrics = {
    status: 'unavailable',
    sampled_at: null,
    cpu: {
      status: 'unavailable',
      usage_percent: null,
      logical_cores: 16,
      error: 'warming up initial CPU sample',
    },
    memory: {
      status: 'unavailable',
      used_bytes: null,
      total_bytes: null,
      error: 'meminfo unreadable',
    },
    gpus: {
      status: 'unsupported',
      devices: [],
      error: 'NVML library not found',
    },
  };

  const treeA = MetricsPanel({ metrics: warmupAndNoNvml, stale: false, nodeStatus: 'online' });
  const textA = collectText(treeA);
  assert.match(textA, /not sampled yet/);
  assert.match(textA, /Unavailable — warming up initial CPU sample/);
  assert.match(textA, /Unavailable — meminfo unreadable/);
  assert.match(textA, /Unsupported — NVML library not found/);
  assert.doesNotMatch(textA, /(?<![\d.])0(?:\.0)?%|0\.0 GiB|0\.0 MiB|0 \/ 0/);
  assert.equal(collectNodes(treeA).filter(n => n.props.role === 'meter').length, 0);

  const perGpuFailure: HostMetrics = {
    status: 'available',
    sampled_at: 1_700_000_123,
    cpu: { status: 'available', usage_percent: 12.3, logical_cores: 8, error: null },
    memory: {
      status: 'available',
      used_bytes: 4 * 1024 ** 3,
      total_bytes: 16 * 1024 ** 3,
      error: null,
    },
    gpus: {
      status: 'available',
      devices: [
        {
          uuid: 'GPU-FAIL',
          index: 0,
          name: 'Tesla T4',
          status: 'unavailable',
          utilization_percent: null,
          vram_used_bytes: null,
          vram_total_bytes: null,
          error: 'NVML device query failed',
        },
      ],
      error: null,
    },
  };

  const treeB = MetricsPanel({ metrics: perGpuFailure, stale: false, nodeStatus: 'online' });
  const textB = collectText(treeB);
  assert.match(textB, /GPU 0: Tesla T4/);
  assert.match(textB, /UtilizationCompute busyUnavailable/);
  assert.match(textB, /VRAMMemory usedUnavailable/);
  assert.match(textB, /NVML device query failed/);
  assert.equal(collectNodes(treeB).filter(n => n.props.role === 'meter').length, 2);
  assert.doesNotMatch(textB, /(?<![\d.])0(?:\.0)?%|(?<![\d.])0\.0 (?:GiB|MiB)/);

  const treeMissing = MetricsPanel({ metrics: undefined, stale: false, nodeStatus: 'online' });
  const textMissing = collectText(treeMissing);
  assert.match(textMissing, /Metrics unavailable/);
  assert.match(textMissing, /[Nn]ot sampled yet/);
  assert.doesNotMatch(textMissing, /Cached metrics/);
  assert.doesNotMatch(textMissing, /0%|0\.0 GiB/);
});

test('MetricsPanel meters retain cached values when stale and never turn invalid samples into zero', () => {
  const metrics: HostMetrics = {
    status: 'available', sampled_at: 1_700_000_000,
    cpu: { status: 'available', usage_percent: 0, logical_cores: 8, error: null },
    memory: { status: 'available', used_bytes: 10, total_bytes: 10, error: null },
    gpus: {
      status: 'available', error: null, devices: [{
        uuid: 'GPU-partial', index: 0, name: 'Partial', status: 'available',
        utilization_percent: null, vram_used_bytes: 5, vram_total_bytes: 10, error: 'utilization unavailable',
      }],
    },
  };
  for (const state of [{ stale: true, nodeStatus: 'online' as const }, { stale: false, nodeStatus: 'offline' as const }]) {
    const tree = MetricsPanel({ metrics, ...state });
    const meters = collectNodes(tree).filter(n => n.props.role === 'meter');
    assert.deepEqual(meters.map(n => n.props['aria-valuenow']), [0, 100, 50]);
    assert.match(collectText(tree), /Cached metrics — not current/);
    assert.match(collectText(tree), /STALE/);
    assert.match(collectText(tree), /UtilizationCompute busyUnavailable/);
    for (const meter of meters) {
      assert.match(String(meter.props['aria-label']), /cached, stale/);
      assert.match(String(meter.props['aria-valuetext']), /stale cached sample/);
    }
  }
  for (const invalid of [NaN, Infinity, -1, 101]) {
    const tree = MetricsPanel({
      metrics: { ...metrics,
        cpu: { ...metrics.cpu, usage_percent: invalid },
        memory: { ...metrics.memory, total_bytes: 0 },
        gpus: { ...metrics.gpus, devices: [{ ...metrics.gpus.devices[0], utilization_percent: invalid, vram_used_bytes: 11 }] },
      }, stale: false, nodeStatus: 'online',
    });
    assert.equal(collectNodes(tree).filter(n => n.props.role === 'meter').length, 0);
    assert.doesNotMatch(collectText(tree), /NaN|Infinity/);
  }
  const unavailable = MetricsPanel({
    metrics: { ...metrics, cpu: { ...metrics.cpu, status: 'unavailable' },
      memory: { ...metrics.memory, status: 'unsupported' },
      gpus: { ...metrics.gpus, devices: [{ ...metrics.gpus.devices[0], status: 'unavailable', utilization_percent: 50 }] },
    }, stale: false, nodeStatus: 'online',
  });
  assert.equal(collectNodes(unavailable).filter(n => n.props.role === 'meter').length, 0);
});

test('MetricsPanel renders an explicit STALE indicator when a peer is disconnected or stale', () => {
  const treeDisconnected = MetricsPanel({
    metrics: undefined,
    stale: false,
    nodeStatus: 'offline',
  });
  const textDisconnected = collectText(treeDisconnected);
  const badgesDisconnected = collectNodes(treeDisconnected).filter(
    n => typeof n.props.class === 'string' && n.props.class.includes('badge-stale'),
  );
  assert.equal(badgesDisconnected.length, 1);
  assert.equal(collectText(badgesDisconnected[0]), 'STALE');
  assert.match(String(treeDisconnected.props.class), /metrics-stale/);
  assert.match(textDisconnected, /STALE/);
  assert.match(textDisconnected, /offline/);

  const treeStale = MetricsPanel({
    metrics: undefined,
    stale: true,
    nodeStatus: 'online',
  });
  const badgesStale = collectNodes(treeStale).filter(
    n => typeof n.props.class === 'string' && n.props.class.includes('badge-stale'),
  );
  assert.equal(badgesStale.length, 1);
  assert.equal(collectText(badgesStale[0]), 'STALE');
  assert.match(String(treeStale.props.class), /metrics-stale/);
  assert.match(collectText(treeStale), /STALE/);
});

test('operation history is collapsed, preserves errors and does not masquerade as a live alert', () => {
  const operation = { id: 'old-failure', action: 'start', state: 'failed', error: 'readiness timed out' };
  const tree = OperationStatus({ operation });
  assert.ok(tree);
  assert.equal(tree.type, 'details');
  assert.notEqual(tree.props.open, true);
  assert.match(collectText(tree), /Last operation: start — failed \(history\)/);
  assert.match(collectText(tree), /readiness timed out/);
  assert.ok(collectNodes(tree).every(n => n.props.role !== 'alert'));
  assert.equal(currentEnvironmentError(operation.error, operation), null);
  assert.equal(currentEnvironmentError('new observation failure', operation), 'new observation failure');
  assert.equal(currentEnvironmentError(operation.error, { ...operation, state: 'running' }), operation.error);
  assert.equal(currentEnvironmentError('observation failure', null), 'observation failure');
  assert.equal(OperationStatus({ operation: null }), null);
});

test('submission guard protects the single tracker across nodes and projects until outcome resolution', () => {
  const guard = createSubmissionGuard();
  let tracked = '';
  let posts = 0;
  const submit = (target: string) => {
    if (!guard.tryBegin()) return false;
    tracked = target;
    posts++;
    return true;
  };
  assert.equal(submit('node-a/project-a/request-1'), true);
  // Before any state rerender, a second click cannot replace the tracker.
  assert.equal(submit('node-b/project-b/request-2'), false);
  // A timeout or failed outcome lookup deliberately does not resolve the latch.
  assert.equal(submit('node-a/project-c/request-3'), false);
  assert.equal(tracked, 'node-a/project-a/request-1');
  assert.equal(posts, 1);
  // A known acceptance/rejection, successful lookup or definitive 404 releases it.
  guard.resolve();
  assert.equal(submit('node-b/project-b/request-4'), true);
  assert.equal(tracked, 'node-b/project-b/request-4');
  assert.equal(posts, 2);
  assert.equal(submit('node-c/project-c/request-5'), false);
  guard.resolve();
  assert.equal(submit('node-c/project-c/request-6'), true);
});

test('active operations retain prominent live feedback for every in-flight state', () => {
  for (const state of ['accepted', 'queued', 'running']) {
    assert.equal(isOperationActive(state), true);
    const tree = OperationStatus({ operation: { id: 'op', action: 'stop', state, error: null } });
    assert.ok(tree);
    assert.equal(tree.props.role, 'status');
    assert.match(collectText(tree), new RegExp(`In progress: stop — ${state}`));
  }
  assert.equal(isOperationActive('succeeded'), false);
  assert.equal(isOperationActive(undefined), false);
});

test('subscribeEvents triggers resync on metrics_changed SSE events', async () => {
  class FakeEventSource {
    static latest: FakeEventSource | null = null;
    listeners = new Map<string, Array<(e: { data?: string }) => void>>();

    constructor(_url: string) {
      FakeEventSource.latest = this;
    }
    addEventListener(type: string, listener: (e: { data?: string }) => void) {
      const list = this.listeners.get(type) ?? [];
      list.push(listener);
      this.listeners.set(type, list);
    }
    emit(type: string, payload?: unknown) {
      const event = payload === undefined ? {} : { data: JSON.stringify(payload) };
      for (const listener of this.listeners.get(type) ?? []) {
        listener(event);
      }
    }
    close() {}
  }

  let resyncCount = 0;
  const unsubscribe = subscribeEvents(
    '/api/v1/events',
    {
      onResync: () => {
        resyncCount++;
      },
    },
    FakeEventSource as unknown as typeof EventSource,
  );

  assert.equal(resyncCount, 1);
  FakeEventSource.latest!.emit('metrics_changed', {
    event: 'metrics_changed',
    boot_id: 'b1',
    revision: 1,
    node_id: 'n1',
  });
  await new Promise(resolve => setTimeout(resolve, 0));
  assert.equal(resyncCount, 2);
  unsubscribe();
});
