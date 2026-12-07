import { test } from 'node:test';
import assert from 'node:assert/strict';
import type { Snapshot } from './api';
import { fleetModel, FleetEnvironment } from './fleet';

const env = { environment: 'primary', service: 'llama-main', container: 'running', server: 'ready', active: { model: 'm', version: 'context-64k' }, models: [{ id: 'm', path: 'weights.gguf' }] } as Snapshot;
const flatten = (node: any): string => Array.isArray(node) ? node.map(flatten).join('') : typeof node === 'object' && node ? flatten(node.props?.children) : node == null ? '' : String(node);
const nodes = (node: any): any[] => Array.isArray(node) ? node.flatMap(nodes) : node && typeof node === 'object' ? [node, ...nodes(node.props?.children)] : [];
const find = (tree: any, className: string) => nodes(tree).find(node => String(node.props?.class ?? '').split(' ').includes(className));

test('fleet model and preset come only from the confirmed ready selection', () => {
  assert.deepEqual(fleetModel(env), { model: 'weights.gguf', preset: 'context-64k' });
  for (const server of ['stopped', 'unknown', 'starting']) assert.deepEqual(fleetModel({ ...env, server }), { model: 'None', preset: 'None' });
  assert.deepEqual(fleetModel({ ...env, active: null }), { model: 'None', preset: 'None' });
  assert.deepEqual(fleetModel({ ...env, requested: { model: 'other', version: 'draft' } }), { model: 'weights.gguf', preset: 'context-64k' });
});
test('compact fleet preserves independent states, full model/preset and accessible scope', () => {
  for (const stale of [false, true]) {
    const view = FleetEnvironment({ env, stale });
    assert.match(flatten(view), /running.*llama\.cpp ready.*weights.gguf.*context-64k/);
    assert.doesNotMatch(flatten(view), /Environment:|Context \(launch\)/);
    assert.equal(find(view, 'fleet-server-ready') !== undefined, !stale);
    assert.equal(find(view, 'fleet-model').props.title, `Loaded model: weights.gguf${stale ? ' (cached)' : ''}`);
    assert.equal(find(view, 'fleet-preset').props.title, `Confirmed preset: context-64k${stale ? ' (cached)' : ''}`);
    for (const key of ['fleet-model', 'fleet-preset']) assert.equal(flatten(find(view, key).props.children[0]), stale ? '◷' : '✓');
    assert.equal(view.props['aria-label'], 'Environment primary, service llama-main');
    const pair = find(view, 'fleet-state-pair').props.children;
    assert.equal(String(pair[0].props.class ?? '').includes('fleet-row-active'), !stale);
  }
});
test('stopped and unknown nodes show one meaningful empty selection rather than None repeats', () => {
  for (const state of ['stopped', 'unknown']) {
    const tree = FleetEnvironment({ env: { ...env, server: state }, stale: false });
    assert.match(flatten(tree), /No loaded model/);
    assert.doesNotMatch(flatten(tree), /None|Preset:/);
    assert.equal(find(tree, 'fleet-preset'), undefined);
    assert.equal(find(tree, 'fleet-server-ready'), undefined);
    assert.equal(String(find(tree, 'fleet-state-pair').props.children[0].props.class).includes('fleet-row-active'), true);
  }
});
test('container does not imply inference readiness and cached states never appear ready-green', () => {
  const tree = FleetEnvironment({ env: { ...env, container: 'stopped' }, stale: false });
  assert.equal(String(find(tree, 'fleet-state-pair').props.children[0].props.class ?? '').includes('fleet-row-active'), false);
  assert.ok(find(tree, 'fleet-server-ready'));
  assert.equal(nodes(FleetEnvironment({ env, stale: true })).some(node => String(node.props?.class).includes('fleet-row-active')), false);
});
