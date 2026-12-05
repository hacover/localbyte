import test from 'node:test';
import assert from 'node:assert/strict';
import { MetricHistory, chartSegments, MAX_SAMPLES, type HistorySample } from './history';
import { resourceChart } from './chart';
import { formatBytes } from './metrics';
import type { DashboardState } from './freshness';
import type { HostMetrics } from './api';

const START = 1_800_000_000_000;
const metrics = (at = START, cpu = 20): HostMetrics => ({ status: 'available', sampled_at: at, cpu: { status: 'available', usage_percent: cpu, logical_cores: 8 }, memory: { status: 'available', used_bytes: 8e9, total_bytes: 16e9 }, gpus: { status: 'available', devices: ['uuid-a', 'uuid-b'].map((uuid, index) => ({ uuid, index, name: uuid, status: 'available', utilization_percent: index * 70, vram_used_bytes: 2e9, vram_total_bytes: 8e9 })) } });
function state(at = START): DashboardState {
  const nodes = ['a', 'b'].map(node_id => ({ node_id, name: node_id, api_version: '1', is_local: node_id === 'a', stale: false, status: 'online' as const, last_seen: at, endpoint: null, error: null }));
  return { inventory: { local_node_id: 'a', nodes, boot_id: 'fleet', revision: 1 }, inventoryHealth: { succeededAt: at }, snapshotHealth: Object.fromEntries(nodes.map(n => [n.node_id, { succeededAt: at }])), snapshots: Object.fromEntries(nodes.map(n => [n.node_id, { ...n, snapshot: { node: n.node_id, boot_id: 'boot', observed_at: at, projects: [], environments: [], metrics: metrics(at, n.node_id === 'a' ? 20 : 80) } }])) };
}
function advance(s: DashboardState, at: number) {
  s.inventoryHealth = { succeededAt: at };
  for (const id of ['a','b']) {
    s.snapshotHealth[id] = { succeededAt: at };
    s.snapshots[id].snapshot!.observed_at = at;
    s.snapshots[id].snapshot!.metrics!.sampled_at = at;
  }
}
const selectCpu = (s: HistorySample) => s.cpu;
test('all nodes observed independently; exact timestamp dedup; GPU identity is UUID not index', () => {
  const h = new MetricHistory(), s = state();
  h.observe(s, START); h.observe(s, START + 1);
  assert.equal(h.nodes.get('a')!.samples.length, 1);
  assert.equal(h.nodes.get('b')!.samples[0].cpu, 80);
  advance(s, START + 2000);
  s.snapshots.a.snapshot!.metrics!.gpus.devices.reverse();
  h.observe(s, START + 2000);
  const a = h.nodes.get('a')!.samples;
  assert.equal(a[1].gpus['uuid-a'].utilization, 0);
  assert.equal(a[1].gpus['uuid-b'].utilization, 70);
  assert.equal(chartSegments(a, selectCpu, START + 2000)[0].length, 2);
});
test('no invented zeros: invalid, unavailable, missing metrics and stale/reconnect break history', () => {
  const h = new MetricHistory(), s = state(); h.observe(s, START);
  advance(s, START + 2000);
  const m = s.snapshots.a.snapshot!.metrics!;
  m.cpu.usage_percent = NaN; m.memory.used_bytes = -1; m.gpus.devices[0].status = 'unavailable';
  h.observe(s, START + 2000);
  const frame = h.nodes.get('a')!.samples[1];
  assert.equal(frame.cpu, null); assert.equal(frame.ram, null); assert.equal(frame.gpus['uuid-a'].memory, null);
  advance(s, START + 4000); m.cpu.usage_percent = 40;
  h.observe(s, START + 4000);
  assert.equal(chartSegments(h.nodes.get('a')!.samples, selectCpu, START + 4000).length, 2);
  s.snapshotHealth.a.error = 'offline'; h.observe(s, START + 5000);
  advance(s, START + 6000); h.observe(s, START + 6000);
  assert.equal(h.nodes.get('a')!.samples.at(-1)!.breakBefore, true);
  h.observe(s, START + 37_000); // expired while no refresh arrives
  advance(s, START + 38_000); h.observe(s, START + 38_000);
  assert.equal(h.nodes.get('a')!.samples.at(-1)!.breakBefore, true);
  s.snapshots.a.snapshot!.metrics = undefined; h.observe(s, START + 39_000);
  assert.equal(h.nodes.get('a')!.interrupted, true);
});
test('inventory failure, unavailable collector, invalid/future timestamps add no points', () => {
  for (const kind of ['inventory', 'collector', 'timestamp', 'future', 'offline'] as const) {
    const h = new MetricHistory(), s = state();
    if (kind === 'inventory') s.inventoryHealth.error = 'failed';
    if (kind === 'collector') s.snapshots.a.snapshot!.metrics!.status = 'unavailable';
    if (kind === 'timestamp') s.snapshots.a.snapshot!.metrics!.sampled_at = null;
    if (kind === 'future') s.snapshots.a.snapshot!.metrics!.sampled_at = START + 1000;
    if (kind === 'offline') s.snapshots.a.status = 'offline';
    h.observe(s, START); assert.equal(h.nodes.get('a')!.samples.length, 0, kind);
  }
});
test('GPU removal and re-add, capacity changes and missing polls create separate segments', () => {
  const h = new MetricHistory(), s = state(); h.observe(s, START);
  const m = s.snapshots.a.snapshot!.metrics!, gpu = m.gpus.devices[0];
  advance(s, START + 2000); m.gpus.devices = [m.gpus.devices[1]]; h.observe(s, START + 2000);
  advance(s, START + 4000); m.gpus.devices.push(gpu); m.memory.total_bytes = 32e9; h.observe(s, START + 4000);
  const samples = h.nodes.get('a')!.samples;
  assert.equal(chartSegments(samples, s => s.gpus['uuid-a']?.utilization ?? null, START + 4000).length, 2);
  assert.equal(chartSegments(samples, s => s.ram, START + 4000).length, 2);
  advance(s, START + 24_000); h.observe(s, START + 24_000);
  assert.equal(chartSegments(h.nodes.get('a')!.samples, selectCpu, START + 24_000).length, 2);
});
test('prune by 60s and bounded count; removed nodes freed; high-water dedup survives prune', () => {
  const h = new MetricHistory(), s = state();
  for (let i=0;i<200;i++) { advance(s, START+i*100); h.observe(s, START+i*100); }
  assert.equal(h.nodes.get('a')!.samples.length, MAX_SAMPLES);
  h.observe(s, START + 90_000); assert.equal(h.nodes.get('a')!.samples.length, 0);
  s.inventory!.nodes = s.inventory!.nodes.filter(n => n.node_id === 'a'); h.observe(s, START + 90_001);
  assert.equal(h.nodes.has('b'), false);
});
test('seconds normalize; out-of-order ignored, new boot resets, browser rollback resets safely', () => {
  const h = new MetricHistory(), s = state(); s.snapshots.a.snapshot!.metrics!.sampled_at = START/1000; h.observe(s, START);
  assert.equal(h.nodes.get('a')!.samples[0].at, START);
  advance(s, START + 2000); h.observe(s, START + 2000);
  s.snapshots.a.snapshot!.metrics!.sampled_at = START + 1000; h.observe(s, START + 3000);
  assert.equal(h.nodes.get('a')!.samples.length, 2);
  advance(s, START + 4000); h.observe(s, START + 4000);
  assert.equal(h.nodes.get('a')!.samples.at(-1)!.breakBefore, true);
  s.snapshots.a.snapshot!.boot_id = 'new-boot'; h.observe(s, START + 4001);
  assert.equal(h.nodes.get('a')!.samples.length, 1);
  h.observe(s, START + 3500); assert.equal(h.nodes.get('a')!.samples.length, 0); // sample now in future
});
test('reconnect with repeated snapshot cannot add a point or bridge the outage', () => {
  const h = new MetricHistory(), s = state(); h.observe(s, START);
  s.snapshotHealth.a.error = 'unverified'; h.observe(s, START + 1000);
  delete s.snapshotHealth.a.error; h.observe(s, START + 2000);
  assert.equal(h.nodes.get('a')!.samples.length, 1);
  advance(s, START + 4000); h.observe(s, START + 4000);
  assert.equal(chartSegments(h.nodes.get('a')!.samples, selectCpu, START + 4000).length, 2);
});
test('cached availability changes interrupt without adding samples; permanently unsupported GPUs do not break CPU', () => {
  const h = new MetricHistory(), s = state(); h.observe(s, START);
  s.snapshots.a.snapshot!.metrics!.gpus.devices = [];
  h.observe(s, START + 1);
  assert.equal(h.nodes.get('a')!.samples.length, 1);
  advance(s, START + 2000); h.observe(s, START + 2000);
  assert.equal(h.nodes.get('a')!.samples.at(-1)!.breakBefore, true);
  s.snapshots.a.snapshot!.metrics!.gpus.status = 'unsupported';
  h.observe(s, START + 2001);
  advance(s, START + 4000); h.observe(s, START + 4000);
  assert.equal(h.nodes.get('a')!.samples.at(-1)!.breakBefore, false);
});
test('SVG accessible summary includes units/count/gaps; single measurement is a dot, not a waveform', () => {
  const h = new MetricHistory(); h.observe(state(), START);
  const samples = h.nodes.get('a')!.samples;
  const cpu = resourceChart('CPU utilization', samples, selectCpu, START);
  const ram = resourceChart('RAM', samples, s => s.ram, START, formatBytes);
  const children = (v: any): any[] => !v || typeof v !== 'object' ? [] : Array.isArray(v) ? v.flatMap(children) : [v, ...children(v.props?.children)];
  const nodes = children(cpu);
  assert.match(nodes.find(v => v.type === 'svg').props['aria-label'], /0–100% utilization.*1 observed samples.*gaps/);
  assert.equal(nodes.filter(v => v.type === 'polyline').length, 0);
  assert.equal(nodes.filter(v => v.type === 'circle').length, 1);
  const ramNodes = children(ram);
  assert.match(ramNodes.find(v => v.type === 'svg').props['aria-label'], /GiB capacity scale.*used bytes.*scale label/);
  assert.equal(ramNodes.filter(v => v.type === 'circle').length, 1);
  assert.equal(ramNodes.filter(v => v.props?.class === 'chart-total' || v.props?.class === 'chart-capacity-dot').length, 0);
  const joined = children(resourceChart('RAM', [samples[0], { ...samples[0], at: START + 2000, breakBefore: false }], s => s.ram, START + 2000, formatBytes));
  assert.equal(joined.filter(v => v.type === 'polyline').length, 1);
  assert.equal(joined.filter(v => v.type === 'circle').length, 2);
});
