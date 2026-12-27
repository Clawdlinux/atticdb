import test from 'node:test';
import assert from 'node:assert/strict';
import './graph.js';

const { buildGraph, layoutGraph, filterGraph, pickLinks } = globalThis.atticGraph;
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

test('issues are capped by citations, ties by id, and dropped links are counted', () => {
  const facts = Array.from({ length: 6 }, (_, i) => {
    const start = Math.floor(i / 2) * 50;
    const issues = Array.from({ length: 50 }, (_, j) => '#' + (start + j)).join(' ');
    return fact(`repo/x/${i}`, issues);
  });
  facts.push(fact('repo/x/6', facts[0].content));
  const g = buildGraph(facts);
  const refs = g.nodes.filter((n) => n.type === 'ref').map((n) => n.id);
  assert.equal(refs.length, 100);
  assert.equal(g.refsLeft, 50);
  assert.equal(g.edges.filter((e) => e.type === 'ref').length, 250);
  assert.equal(g.links.filter((e) => e.type === 'ref').length, 250);
  assert.equal(layoutGraph(g).size, g.nodes.length);
  assert.ok(refs.includes('ref:repo/x/#0'));
  assert.ok(refs.includes('ref:repo/x/#149'));
  assert.ok(refs.includes('ref:repo/x/#49'));
  assert.ok(!refs.includes('ref:repo/x/#50'));
});

test('two facts citing 5,000 issues only read 50 distinct issues each', () => {
  const issues = Array.from({ length: 5000 }, (_, i) => '#' + i);
  const facts = [fact('repo/x/a', issues.join(' ')), fact('repo/x/b', issues.join(' '))];
  const g = buildGraph(facts);
  assert.equal(g.nodes.filter((n) => n.type === 'ref').length, 50);
  assert.equal(g.edges.filter((e) => e.type === 'ref').length, 100);
  assert.equal(g.links.filter((e) => e.type === 'ref').length, 100);
  assert.equal(g.refsLeft, 0);
  assert.equal(layoutGraph(g).size, 53);
});

test('directed links are kept for text while each pair draws only once', () => {
  const g = buildGraph([
    fact('repo/x/a', 'repo/x/b repo/x/c', { relates_to: ['repo/x/b', 'repo/x/b'] }),
    fact('repo/x/b', 'repo/x/a', { relates_to: ['repo/x/a'] }),
    fact('repo/x/c', 'repo/x/a'),
  ]);
  assert.deepEqual(edges(g, 'relates'), [['fact:repo/x/a', 'fact:repo/x/b']]);
  assert.deepEqual(edges(g, 'mentions'), [['fact:repo/x/a', 'fact:repo/x/c']]);
  assert.deepEqual(g.links.filter((e) => e.type === 'relates').map((e) => [e.from, e.to]),
    [['fact:repo/x/a', 'fact:repo/x/b'], ['fact:repo/x/b', 'fact:repo/x/a']]);
  assert.deepEqual(g.links.filter((e) => e.type === 'mentions').map((e) => [e.from, e.to]),
    [['fact:repo/x/a', 'fact:repo/x/c'], ['fact:repo/x/c', 'fact:repo/x/a']]);
  assert.equal(g.links.length, 4);
});

test('picked links put the selection first and cap the stable remainder', () => {
  assert.equal(typeof pickLinks, 'function');
  const links = Array.from({ length: 205 }, (_, i) => ({ from: `f${i}`, to: 'other', type: 'mentions' }));
  links[201].to = 'picked';
  links[202].from = 'picked';
  assert.deepEqual(pickLinks(links, 'picked'), {
    rows: [links[201], links[202], ...links.slice(0, 198)], left: 5,
  });
  assert.deepEqual(pickLinks(links), { rows: links.slice(0, 200), left: 5 });
  assert.deepEqual(pickLinks(links, 'absent', 2), { rows: links.slice(0, 2), left: 203 });
  assert.deepEqual(pickLinks([], 'picked'), { rows: [], left: 0 });
  assert.equal(links[201].to, 'picked');
});

test('mentions and issue refs scan only the first 20,000 characters', () => {
  const prefix = 'x'.repeat(20000);
  const g = buildGraph([
    fact('repo/x/a', prefix + ' repo/x/b #42'),
    fact('repo/x/b', prefix + ' #42'),
    fact('repo/x/c', ' '.repeat(19988) + 'repo/x/d #43'),
    fact('repo/x/d', ' '.repeat(19997) + '#43'),
  ]);
  assert.deepEqual(edges(g, 'mentions'), [['fact:repo/x/c', 'fact:repo/x/d']]);
  assert.deepEqual(g.nodes.filter((n) => n.type === 'ref').map((n) => n.id), ['ref:repo/x/#43']);
  assert.equal(g.partial, 2);
});

test('partial counts each drawn fact cut by length or distinct issues once', () => {
  const issues = Array.from({ length: 51 }, (_, i) => '#' + i).join(' ');
  const g = buildGraph([
    fact('repo/x/a', issues + ' ' + 'x'.repeat(20000)),
    fact('repo/x/b', issues),
    fact('repo/x/c', Array.from({ length: 50 }, (_, i) => '#' + i).join(' ') + ' #0 #0'),
    fact('repo/x/d', 'x'.repeat(20000)),
    fact('repo/x/e', 'x'.repeat(20001), { relates_to: ['repo/x/d'] }),
  ]);
  assert.equal(g.partial, 3);
  assert.deepEqual(edges(g, 'relates'), [['fact:repo/x/e', 'fact:repo/x/d']]);
  assert.equal(g.refsLeft, 0);
  assert.equal(buildGraph([fact('repo/x/a', issues)], { max: 0 }).partial, 0);
  assert.equal(filterGraph([fact('repo/x/a', issues), fact('repo/y/b', issues)], 'repo/y/').partial, 1);
});

test('folder filters keep no-prefix and repo keys apart', () => {
  const facts = [fact('plain', '', { relates_to: ['repo/x/a', 'gone'] }), fact('repo/x', '', { relates_to: ['repo/x/a'] }),
    fact('repo/x/a'), fact('repo/y/b')];
  assert.deepEqual(filterGraph(facts, ':').nodes.filter((n) => n.type === 'fact').map((n) => n.key), ['plain']);
  assert.equal(filterGraph(facts, ':').missing, 1);
  assert.deepEqual(filterGraph(facts, 'repo/').nodes.filter((n) => n.type === 'fact').map((n) => n.key), ['repo/x']);
  assert.equal(filterGraph(facts, 'repo/').missing, 0);
  assert.equal(filterGraph(facts, '').facts, 4);
});

test('same input, same picture', () => {
  const g = buildGraph([fact('repo/x/a', 'repo/x/b'), fact('repo/x/b'), fact('user/c')]);
  assert.deepEqual(layoutGraph(g), layoutGraph(g));
});

test('every node is inside the frame', () => {
  for (const size of [0, 1, 300]) {
    const g = buildGraph(Array.from({ length: size }, (_, i) => fact(`repo/x/${i}`)));
    const pos = layoutGraph(g, { width: 320, height: 220 });
    assert.equal(pos.size, g.nodes.length);
    for (const { x, y } of pos.values()) {
      assert.ok(Number.isFinite(x) && x >= 20 && x <= 300, `${size}: x=${x}`);
      assert.ok(Number.isFinite(y) && y >= 20 && y <= 200, `${size}: y=${y}`);
    }
  }
});

test('linked nodes sit closer', () => {
  const facts = Array.from({ length: 20 }, (_, i) => {
    const group = i < 10 ? 0 : 1;
    const target = group * 10 + (i + 1) % 10;
    return fact(`repo/x/${i}`, '', { relates_to: [`repo/x/${target}`] });
  });
  const pos = layoutGraph(buildGraph(facts));
  const distance = (i, j) => Math.hypot(pos.get(`fact:repo/x/${i}`).x - pos.get(`fact:repo/x/${j}`).x,
    pos.get(`fact:repo/x/${i}`).y - pos.get(`fact:repo/x/${j}`).y);
  let inside = 0, outside = 0;
  for (let i = 0; i < 20; i++) for (let j = i + 1; j < 20; j++) {
    if (Math.floor(i / 10) === Math.floor(j / 10)) inside += distance(i, j);
    else outside += distance(i, j);
  }
  assert.ok(inside / 90 < outside / 100, `${inside / 90} vs ${outside / 100}`);
});

test('layout of 300 facts stays under 500 ms', () => {
  for (const kind of ['plain', 'links', 'folders']) {
    const facts = Array.from({ length: 300 }, (_, i) => kind === 'folders'
      ? fact(`repo/x${i}/fact`)
      : fact(`repo/x/${i}`, kind === 'links' ? `repo/x/${i + 1} #${i} #${i + 1}` : '', null, i));
    const g = buildGraph(facts);
    layoutGraph(g);
    const timings = [];
    for (let i = 0; i < 3; i++) {
      const start = performance.now();
      layoutGraph(g);
      timings.push(performance.now() - start);
    }
    const elapsed = timings.sort((a, b) => a - b)[1];
    console.log(`layoutGraph 300 facts (${kind}): ${elapsed.toFixed(1)} ms`);
    assert.ok(elapsed < 500, `${kind}: ${elapsed.toFixed(1)} ms`);
  }
});

test('a key or issue number cut at the scan limit makes no link', () => {
  const at = (text, kept) => ' '.repeat(20000 - kept) + text;
  const g = buildGraph([
    fact('repo/x/a', at('repo/x/b/more', 8)), fact('repo/x/b', '#12345'),
    fact('repo/x/c', at('#123456', 6)),
  ]);
  assert.deepEqual(g.links, []);
  assert.equal(g.partial, 2);
});

test('long text with no spaces keeps the links before the scan limit', () => {
  const g = buildGraph([fact('repo/x/a', '{"see":"repo/x/b","blob":"' + 'x'.repeat(21000) + '"}'), fact('repo/x/b')]);
  assert.deepEqual(edges(g, 'mentions'), [['fact:repo/x/a', 'fact:repo/x/b']]);
});

test('a fact with hundreds of links does not pile the graph onto 1 spot', () => {
  const keys = [...Array(300)].map((_, i) => 'repo/x/' + i);
  const g = buildGraph(keys.map((key, i) => fact(key, '', i ? null : { relates_to: keys })));
  const spots = [...layoutGraph(g, { width: 640, height: 640 }).values()].map((p) => Math.round(p.x) + ',' + Math.round(p.y));
  assert.ok(new Set(spots).size > 290, `${new Set(spots).size} spots`);
});
