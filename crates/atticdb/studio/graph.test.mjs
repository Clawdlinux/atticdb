import test from 'node:test';
import assert from 'node:assert/strict';
import './graph.js';

const { buildGraph } = globalThis.atticGraph;
const fact = (key, content = '', meta = null, lsn = 1) => ({ key, content, meta, lsn, agent: 'a', commit_time_ns: 1 });
const edges = (g, type) => g.edges.filter((e) => e.type === type).map((e) => [e.from, e.to]);

test('links, mentions and shared issues', () => {
  const g = buildGraph([
    fact('repo/x/a', 'see repo/x/b. #12', { relates_to: ['repo/x/c'] }),
    fact('repo/x/b', '#12'), fact('repo/x/c', '', { relates_to: ['repo/x/a'] }),
    fact('repo/x/bc', 'repo/x/b/more'), fact('repo/y/d', '#12')]);
  assert.deepEqual(edges(g, 'relates'), [['fact:repo/x/a', 'fact:repo/x/c']]);
  assert.deepEqual(edges(g, 'mentions'), [['fact:repo/x/a', 'fact:repo/x/b']]);
  assert.deepEqual(g.nodes.filter((n) => n.type === 'ref').map((n) => n.id), ['ref:repo/x/#12']);
  assert.ok(g.nodes.some((n) => n.id === 'folder:repo/x/' && n.degree === 4));
});

test('bad or missing links never throw', () => {
  const bad = [null, 'x', { relates_to: 'repo/x/b' }, { relates_to: [7, null, 'repo/x/a'] }];
  for (const meta of bad) assert.deepEqual(edges(buildGraph([fact('repo/x/a', '', meta), fact('repo/x/b')]), 'relates'), []);
  assert.equal(buildGraph([fact('repo/x/a', '', { relates_to: ['repo/x/gone'] })]).missing, 1);
  const g = buildGraph([fact('repo/x/a', '', { relates_to: ['repo/x/b', 'repo/x/b'] }), fact('repo/x/b')]);
  assert.deepEqual(edges(g, 'relates'), [['fact:repo/x/a', 'fact:repo/x/b']]);
});

test('prefix and cap', () => {
  const many = Array.from({ length: 5000 }, (_, i) => fact(`repo/x/${i}`, '', null, i));
  const g = buildGraph([...many, fact('user/s')], { prefix: 'repo/x/', max: 300 });
  assert.deepEqual([g.facts, g.left], [300, 4700]);
  assert.ok(g.nodes.some((n) => n.id === 'fact:repo/x/4999') && !g.nodes.some((n) => n.id === 'fact:repo/x/0'));
  assert.equal(buildGraph(many, { max: 0 }).facts, 0);
});

test('whole keys, punctuation and separate issue folders', () => {
  const g = buildGraph([
    fact('repo/x/a', 'repo/x/b. repo/x/b-more /repo/x/b repo/x/bc repo/x/b/c repo/x/b.d #12 #123456 #1'),
    fact('repo/x/b', '#12 #12 #1'), fact('repo/x/c', '#12'),
    fact('repo/y/a', '#12'), fact('repo/y/b', '#12'),
  ]);
  assert.deepEqual(edges(g, 'mentions'), [['fact:repo/x/a', 'fact:repo/x/b']]);
  assert.deepEqual(g.nodes.filter((n) => n.type === 'ref').map((n) => n.id), ['ref:repo/x/#12', 'ref:repo/x/#1', 'ref:repo/y/#12']);
  assert.equal(edges(g, 'ref').filter(([, to]) => to === 'ref:repo/x/#12').length, 3);
});
