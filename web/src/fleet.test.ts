import { test } from 'node:test';
import assert from 'node:assert/strict';
import type { Snapshot } from './api';
import { contextTokens, fleetModel, launchContext, FleetEnvironment } from './fleet';

const env = { environment: 'primary', service: 'llama-main', container: 'running', server: 'ready', active: { model: 'm', version: 'v' }, models: [{ id: 'm', path: 'weights.gguf' }], runner: { launch: { model: 'm', version: 'v', args: ['--ctx-size', '65536'] } } } as Snapshot;

test('context requires explicit positive integer args, no defaults or preset inference', () => {
  for (const [args, expected] of [
    [['--ctx-size', '65536'], 65536], [['--ctx-size=129024'], 129024], [['-c', '4096'], 4096],
    [undefined, undefined], [[], undefined], [['context64k'], undefined], [['-c4096'], undefined],
    [['--ctx-size', '0'], undefined], [['-c', '-1'], undefined], [['--ctx-size'], undefined],
    [['--ctx-size=1.5'], undefined], [['--ctx-size=4K'], undefined], [['-c', 'Infinity'], undefined],
    [['-c', '9007199254740992'], undefined], [['-c', '4096', '-c', '0'], undefined],
  ] as [string[] | undefined, number | undefined][]) assert.equal(launchContext(args), expected);
  assert.equal(contextTokens(65536), '64K tokens');
  assert.equal(contextTokens(129024), '126K tokens');
  assert.equal(contextTokens(4096), '4K tokens');
  assert.equal(contextTokens(4000), '4,000 tokens');
});

test('loaded model requires ready active selection; context additionally requires matching launch', () => {
  assert.deepEqual(fleetModel(env), { model: 'weights.gguf', context: 65536 });
  for (const server of ['stopped', 'unknown', 'starting']) assert.deepEqual(fleetModel({ ...env, server }), { model: 'None', context: undefined });
  assert.deepEqual(fleetModel({ ...env, active: null }), { model: 'None', context: undefined });
  for (const launch of [null, { model: 'other', version: 'v' }, { model: 'm', version: 'other' }, { model: 'm', version: 'v' }]) {
    assert.deepEqual(fleetModel({ ...env, runner: { ...env.runner!, launch } }), { model: 'weights.gguf', context: undefined });
  }
});

test('environment lines identify environment, container, server, model and configured context; cached never green', () => {
  const text = (node: any): string => node == null ? '' : typeof node === 'object' ? text(node.props?.children) : String(node);
  const flatten = (node: any): string => Array.isArray(node) ? node.map(flatten).join('') : typeof node === 'object' && node ? flatten(node.props?.children) : text(node);
  for (const stale of [false, true]) {
    const view = FleetEnvironment({ env, stale });
    const children = view.props.children as any[];
    assert.match(flatten(view), /Environment: primary.*Container: running.*llama.cpp server: ready.*Model: weights.gguf.*Context \(launch\): 64K tokens/);
    assert.equal(children[2].props.class.includes('fleet-server-ready'), !stale);
    assert.equal(flatten(view).includes('(cached)'), stale);
    assert.match(children[4].props.title, /65,536 tokens.*not observed runtime capacity/);
  }
});
