import test from 'node:test';
import assert from 'node:assert/strict';
import { request, actionPath, controlPath, type Snapshot, type Project } from './api';
import { ContainerControls } from './controls';
import { SelectionControls } from './selection';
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
test('selectors show configured versions and grouped models, use IDs and disable while busy', () => {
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
    const selects = nodes.filter(n => n.type === 'select');
    assert.equal(selects.length, 2);
    assert.ok(selects.every(n => n.props.disabled === busy));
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
    const label = toChildArray(buttons[0].props.children as never).join('');
    assert.match(label, /project one/);
    if (service) assert.match(label, /service-a/);
    (buttons[1].props.onClick as () => void)();
    assert.equal(path, controlPath('one', 'stop', service));
    await request(path, true, async (_, init) => { assert.equal(init?.body, '{}'); return new Response('{}'); });
  }
  assert.equal(controlPath('a/b', 'start', 'c d'), '/api/v1/local/projects/a%2Fb/services/c%20d/start');
});
test('snapshot read returns status and disables cache', async () => {
  const data = await request('/snapshot', false, async (_, init) => {
    assert.equal(init?.cache, 'no-store');
    return new Response(JSON.stringify({ server: 'ready' }));
  });
  assert.deepEqual(data, { server: 'ready' });
});
