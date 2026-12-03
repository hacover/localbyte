import test from 'node:test';
import assert from 'node:assert/strict';
import { DashboardReads, expired, FRESHNESS_MS, inventoryStale, targetStale, readStatus, READ_TIMEOUT_MS, type DashboardState } from './freshness';
import type { NodesResponse, PeerSnapshotResponse } from './api';
import { MetricsPanel } from './metrics';
import { createSubmissionGuard } from './operation';

const START = 1_800_000_000_000;
function inventory(): NodesResponse {
  return { local_node_id: 'a', boot_id: 'boot', revision: 1, nodes: ['a', 'b'].map(node_id => ({
    node_id, name: node_id, api_version: '1', is_local: node_id === 'a', status: 'online',
    stale: false, last_seen: START / 1000, endpoint: null, error: null,
  })) };
}
function snapshot(id: string, time = START): PeerSnapshotResponse {
  return { node_id: id, name: id, is_local: id === 'a', status: 'online', stale: false,
    last_seen: time / 1000, error: null, snapshot: { node: id, observed_at: time / 1000,
      projects: [], environments: [], metrics: { sampled_at: time / 1000, status: 'available',
        cpu: { status: 'available', usage_percent: 37, logical_cores: 4 },
        memory: { status: 'available', used_bytes: 25, total_bytes: 100 },
        gpus: { status: 'unsupported', devices: [] } } } };
}
function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((a, b) => { resolve = a; reject = b; });
  return { promise, resolve, reject };
}
function harness() {
  let now = START;
  let inventoryError = false;
  const failures = new Set<string>();
  const reads = new DashboardReads(() => {}, async <T>(path: string) => {
    if (path === '/api/v1/nodes') {
      if (inventoryError) throw new Error('inventory failed');
      return inventory() as T;
    }
    const id = path.split('/')[4];
    if (failures.has(id)) throw new Error(`snapshot ${id} failed`);
    return snapshot(id, now) as T;
  }, () => now);
  return { reads, failures, setTime: (t: number) => { now = t; }, failInventory: (fail: boolean) => { inventoryError = fail; } };
}

test('read deadline bounds a silently stalled fetch, even if fetch ignores abort', async t => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const original = globalThis.fetch;
  let signal: AbortSignal | undefined;
  globalThis.fetch = async (_url, init) => {
    signal = init?.signal as AbortSignal;
    return new Promise<Response>(() => {});
  };
  try {
    const read = readStatus('/api/v1/nodes');
    const rejected = assert.rejects(read, /timed out/);
    t.mock.timers.tick(READ_TIMEOUT_MS);
    await rejected;
    assert.equal(signal?.aborted, true);
  } finally {
    globalThis.fetch = original;
    t.mock.timers.reset();
  }
});

test('inventory read failure immediately unverifies every cached target, independent of transport', async () => {
  const h = harness();
  await h.reads.refresh();
  const cached = h.reads.state.snapshots;
  assert.equal(targetStale(h.reads.state, 'a', START), false);
  h.failInventory(true);
  await h.reads.refresh();
  assert.equal(inventoryStale(h.reads.state, START), true);
  for (const id of ['a', 'b']) assert.equal(targetStale(h.reads.state, id, START), true);
  assert.equal(h.reads.state.snapshots, cached);
  assert.equal(h.reads.state.inventoryHealth.succeededAt, START);
  h.failInventory(false);
  h.failures.add('b');
  await h.reads.refresh();
  assert.equal(inventoryStale(h.reads.state, START), false);
  assert.equal(targetStale(h.reads.state, 'a', START), false);
  assert.equal(targetStale(h.reads.state, 'b', START), true);
  h.failures.clear();
  await h.reads.refresh();
  assert.equal(targetStale(h.reads.state, 'b', START), false);
});

test('partial snapshot failure retains values and only blocks that node, then recovers', async () => {
  const h = harness();
  await h.reads.refresh();
  const b = h.reads.state.snapshots.b;
  h.failures.add('b');
  await h.reads.refresh();
  assert.equal(targetStale(h.reads.state, 'a', START), false);
  assert.equal(targetStale(h.reads.state, 'b', START), true);
  assert.equal(h.reads.state.snapshots.b, b);
  h.failures.clear();
  await h.reads.refresh();
  assert.equal(targetStale(h.reads.state, 'b', START), false);
});

test('a successful HTTP response with no snapshot retains cached data but cannot reverify it', async () => {
  let missing = false;
  const reads = new DashboardReads(() => {}, async <T>(path: string) => {
    if (path === '/api/v1/nodes') return inventory() as T;
    const response = snapshot(path.split('/')[4]);
    return (missing ? { ...response, snapshot: null } : response) as T;
  }, () => START);
  await reads.refresh();
  const cached = reads.state.snapshots.a.snapshot;
  missing = true;
  await reads.refresh();
  assert.equal(reads.state.snapshots.a.snapshot, cached);
  assert.equal(targetStale(reads.state, 'a', START), true);
  missing = false;
  await reads.refresh();
  assert.equal(targetStale(reads.state, 'a', START), false);
});

test('silent expiry uses successful completion and observation age, never pending request start', async () => {
  const h = harness();
  await h.reads.refresh();
  assert.equal(targetStale(h.reads.state, 'a', START + FRESHNESS_MS - 1), false);
  assert.equal(targetStale(h.reads.state, 'a', START + FRESHNESS_MS), true);
  assert.equal(inventoryStale(h.reads.state, START + FRESHNESS_MS), true);
  h.setTime(START + FRESHNESS_MS);
  await h.reads.refresh();
  assert.equal(targetStale(h.reads.state, 'a', START + FRESHNESS_MS), false);
  const staleObservation: DashboardState = { ...h.reads.state, snapshots: { a: snapshot('a') } };
  assert.equal(targetStale(staleObservation, 'a', START + FRESHNESS_MS), true);
  assert.equal(expired(undefined, START), true);
  assert.equal(expired(START + 60_000, START), true);
});

test('all backend stale / unavailable statuses block without inventing offline reachability', async () => {
  const h = harness();
  await h.reads.refresh();
  for (const status of ['offline', 'incompatible', 'conflict', 'probing'] as const) {
    const state = { ...h.reads.state, snapshots: { a: { ...snapshot('a'), status } } };
    assert.equal(targetStale(state, 'a', START), true);
  }
  assert.equal(targetStale({ ...h.reads.state, snapshots: { a: { ...snapshot('a'), stale: true } } }, 'a', START), true);
  assert.equal(targetStale({ ...h.reads.state, snapshots: {} }, 'a', START), true);
  assert.equal(targetStale(h.reads.state, 'removed', START), true);
});

test('pending target does not delay a different target; older async success/failure cannot overwrite resync', async () => {
  const old = deferred<PeerSnapshotResponse>();
  let cycle = 0;
  const reads = new DashboardReads(() => {}, async <T>(path: string) => {
    if (path === '/api/v1/nodes') { cycle++; return inventory() as T; }
    const id = path.split('/')[4];
    if (cycle === 1 && id === 'b') return old.promise as Promise<T>;
    return snapshot(id, START + cycle * 1000) as T;
  }, () => START + cycle * 1000);
  const first = reads.refresh();
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(targetStale(reads.state, 'a', START + 1000), false);
  assert.equal(targetStale(reads.state, 'b', START + 1000), true);
  await reads.refresh();
  const newer = reads.state.snapshots.b;
  old.resolve(snapshot('b'));
  await first;
  assert.equal(reads.state.snapshots.b, newer);
  assert.equal(targetStale(reads.state, 'b', START + 2000), false);
});

test('old inventory failure cannot invalidate newer success and regressed snapshots retain newer data', async () => {
  const delayed = deferred<NodesResponse>();
  let call = 0;
  let regress = false;
  const reads = new DashboardReads(() => {}, async <T>(path: string) => {
    if (path === '/api/v1/nodes') return (++call === 1 ? delayed.promise : Promise.resolve(inventory())) as Promise<T>;
    return snapshot(path.split('/')[4], regress ? START - 1000 : START) as T;
  }, () => START);
  const old = reads.refresh();
  await reads.refresh();
  delayed.reject(new Error('late inventory failure'));
  await old;
  assert.equal(inventoryStale(reads.state, START), false);
  const newer = reads.state.snapshots.a;
  regress = true;
  await reads.refresh();
  assert.equal(reads.state.snapshots.a, newer);
  assert.equal(targetStale(reads.state, 'a', START), true);
});

test('fresh inventory after failure does not reverify targets before their own successful reads', async () => {
  const h = harness();
  await h.reads.refresh();
  h.failInventory(true);
  await h.reads.refresh();
  const pending = deferred<PeerSnapshotResponse>();
  // Use the same state to simulate resumed inventory with a still pending target.
  const reads = new DashboardReads(() => {}, async <T>(path: string) =>
    path === '/api/v1/nodes' ? inventory() as T : pending.promise as Promise<T>, () => START);
  reads.state = h.reads.state;
  const refresh = reads.refresh();
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(inventoryStale(reads.state, START), false);
  assert.equal(targetStale(reads.state, 'a', START), true);
  pending.resolve(snapshot('a'));
  await refresh;
  assert.equal(targetStale(reads.state, 'a', START), false);
});

function nodes(v: any): any[] {
  if (!v || typeof v !== 'object') return [];
  return [v, ...[v.props?.children].flat(Infinity).flatMap(nodes)];
}

test('metric age alone marks cached meters with original values, without blocking fresh state', async () => {
  const h = harness();
  await h.reads.refresh();
  const metrics = snapshot('a').snapshot!.metrics!;
  for (const now of [START + FRESHNESS_MS - 1, START + FRESHNESS_MS]) {
    const tree = MetricsPanel({ metrics, stale: false, nodeStatus: 'online', now });
    const meters = nodes(tree).filter(n => n.props?.role === 'meter');
    assert.deepEqual(meters.map(n => n.props['aria-valuenow']), [37, 25]);
    for (const meter of meters) assert.match(meter.props['aria-label'], now < START + FRESHNESS_MS ? /latest sample/ : /cached, stale/);
  }
  assert.equal(targetStale(h.reads.state, 'a', START), false);
});

test('freshness admission blocks submission without consuming or resolving the unresolved request latch', async () => {
  const h = harness();
  await h.reads.refresh();
  const guard = createSubmissionGuard();
  let posts = 0;
  const submit = (now: number) => {
    if (targetStale(h.reads.state, 'a', now)) return;
    if (!guard.tryBegin()) return;
    posts++;
  };
  submit(START + FRESHNESS_MS);
  assert.equal(posts, 0);
  submit(START);
  assert.equal(posts, 1);
  h.failInventory(true);
  await h.reads.refresh();
  submit(START);
  h.failInventory(false);
  await h.reads.refresh();
  submit(START);
  assert.equal(posts, 1); // recovery never resolves or replays an uncertain command
  guard.resolve(); // only original response / explicit outcome checking resolves it
  submit(START);
  assert.equal(posts, 2);
});
