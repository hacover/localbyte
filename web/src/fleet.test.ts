import { test } from 'node:test';
import assert from 'node:assert/strict';
import type { Snapshot } from './api';
import { fleetModel, FleetEnvironment } from './fleet';

const env = { environment: 'primary', service: 'llama-main', container: 'running', server: 'ready', active: { model: 'm', version: 'context-64k' }, models: [{ id: 'm', path: 'weights.gguf' }] } as Snapshot;

test('fleet model and preset come only from the confirmed ready selection', () => {
  assert.deepEqual(fleetModel(env), { model: 'weights.gguf', preset: 'context-64k' });
  for (const server of ['stopped', 'unknown', 'starting']) {
    assert.deepEqual(fleetModel({ ...env, server }), { model: 'None', preset: 'None' });
  }
  assert.deepEqual(fleetModel({ ...env, active: null }), { model: 'None', preset: 'None' });
  assert.deepEqual(fleetModel({ ...env, requested: { model: 'other', version: 'draft' } }), { model: 'weights.gguf', preset: 'context-64k' });
});

test('fleet rows show only container, llama.cpp, model and preset; cached never green', () => {
  const flatten = (node: any): string => Array.isArray(node) ? node.map(flatten).join('') : typeof node === 'object' && node ? flatten(node.props?.children) : node == null ? '' : String(node);
  for (const stale of [false, true]) {
    const view = FleetEnvironment({ env, stale });
    const children = view.props.children as any[];
    assert.equal(children.length, 4);
    assert.match(flatten(view), /Container: running.*llama\.cpp: ready.*Model: weights.gguf.*Preset: context-64k/);
    assert.doesNotMatch(flatten(view), /Environment:|Context \(launch\)/);
    assert.equal(children[1].props.class.includes('fleet-server-ready'), !stale);
    const icon = children[0].props.children[0].props.children;
    assert.equal(icon.type(icon.props).type, 'svg');
    for (const row of children) assert.equal((row.props.class ?? '').includes('fleet-row-active'), !stale);
    assert.equal(children[1].props.children[0].props.children, '⚙');
    for (const row of children.slice(2)) assert.equal(row.props.children[0].props.children, stale ? '◷' : '✓');
    assert.equal(flatten(view).includes('(cached)'), stale);
    assert.equal(view.props['aria-label'], 'Environment primary, service llama-main');
  }
});

test('container status colors independently from server, model and preset', () => {
  const rows = (state: Snapshot, stale = false) => (FleetEnvironment({ env: state, stale }).props.children as any[]).map(row => (row.props.class ?? '').includes('fleet-row-active'));
  assert.deepEqual(rows({ ...env, server: 'stopped' }), [true, false, false, false]);
  assert.deepEqual(rows({ ...env, container: 'stopped' }), [false, true, true, true]);
  assert.deepEqual(rows({ ...env, active: null }), [true, true, false, false]);
  assert.deepEqual(rows(env, true), [false, false, false, false]);
});
