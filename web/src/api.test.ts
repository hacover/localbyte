import test from 'node:test';
import assert from 'node:assert/strict';
import { request, actionPath } from './api';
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
test('snapshot read returns status and disables cache', async () => {
  const data = await request('/snapshot', false, async (_, init) => {
    assert.equal(init?.cache, 'no-store');
    return new Response(JSON.stringify({ server: 'ready' }));
  });
  assert.deepEqual(data, { server: 'ready' });
});
