(() => {
  'use strict';

  function groupOf(key) {
    if (key.startsWith('user/')) return 'user/';
    const m = /^repo\/[^/]+\//.exec(key);
    if (m) return m[0];
    const i = key.indexOf('/');
    return i > 0 ? key.slice(0, i + 1) : '';
  }

  function wholeKey(content, key) {
    const before = /[A-Za-z0-9_/.-]/;
    const after = /[A-Za-z0-9_/-]/;
    const word = /[A-Za-z0-9_]/;
    let at = content.indexOf(key);
    while (at !== -1) {
      const next = at + key.length;
      if ((at === 0 || !before.test(content[at - 1])) &&
          (next === content.length || (!after.test(content[next]) &&
            !(content[next] === '.' && next + 1 < content.length && word.test(content[next + 1]))))) return true;
      at = content.indexOf(key, at + 1);
    }
    return false;
  }

  function buildGraph(facts, { prefix = '', max = 300 } = {}) {
    const matched = facts.filter((f) => f.key.startsWith(prefix));
    matched.sort((a, b) => b.lsn - a.lsn);
    const drawn = matched.slice(0, max);
    const input = new Set(facts.map((f) => f.key));
    const keys = new Set(drawn.map((f) => f.key));
    const nodes = [];
    const edges = [];
    const nodeMap = new Map();
    const pairs = new Set();
    const refs = new Map();
    const addNode = (id, type, label, group, extra = {}) => {
      if (!nodeMap.has(id)) {
        const node = { id, type, label, group, ...extra, degree: 0 };
        nodeMap.set(id, node);
        nodes.push(node);
      }
      return nodeMap.get(id);
    };
    const addEdge = (from, to, type) => {
      edges.push({ from, to, type });
      nodeMap.get(from).degree++;
      nodeMap.get(to).degree++;
    };
    const pair = (a, b) => (a < b ? a + '\0' + b : b + '\0' + a);
    for (const f of drawn) {
      const group = groupOf(f.key);
      addNode('folder:' + group, 'folder', group || 'Keys with no prefix', group);
      addNode('fact:' + f.key, 'fact', f.key, group, { key: f.key, lsn: f.lsn });
      addEdge('fact:' + f.key, 'folder:' + group, 'in');
    }
    let missing = 0;
    for (const f of drawn) {
      const links = f.meta && Array.isArray(f.meta.relates_to) ? f.meta.relates_to : [];
      const seen = new Set();
      for (const key of links) {
        if (typeof key !== 'string' || key === f.key || seen.has(key)) continue;
        seen.add(key);
        if (!input.has(key)) { missing++; continue; }
        if (!keys.has(key)) continue;
        const id = pair(f.key, key);
        if (pairs.has(id)) continue;
        pairs.add(id);
        addEdge('fact:' + f.key, 'fact:' + key, 'relates');
      }
    }
    for (const f of drawn) {
      for (const target of drawn) {
        if (f.key === target.key || !target.key || pairs.has(pair(f.key, target.key))) continue;
        if (!wholeKey(f.content, target.key)) continue;
        pairs.add(pair(f.key, target.key));
        addEdge('fact:' + f.key, 'fact:' + target.key, 'mentions');
      }
      const group = groupOf(f.key);
      for (const match of f.content.matchAll(/(?<![\w/])#(\d{1,5})(?!\d)/g)) {
        const id = 'ref:' + group + '#' + match[1];
        if (!refs.has(id)) refs.set(id, { group, number: match[1], facts: new Set() });
        refs.get(id).facts.add(f.key);
      }
    }
    for (const [id, ref] of refs) {
      if (ref.facts.size < 2) continue;
      addNode(id, 'ref', '#' + ref.number, ref.group);
      for (const key of ref.facts) addEdge('fact:' + key, id, 'ref');
    }
    return { nodes, edges, facts: drawn.length, left: matched.length - drawn.length, missing };
  }

  globalThis.atticGraph = { groupOf, buildGraph };
})();
