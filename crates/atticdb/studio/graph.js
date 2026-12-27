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

  function pickLinks(links, selected = '', max = 200) {
    const own = [], rest = [];
    for (const link of links) {
      if (selected && (link.from === selected || link.to === selected)) {
        if (own.length < max) own.push(link);
      } else if (rest.length < max) rest.push(link);
    }
    return { rows: own.concat(rest).slice(0, max), left: Math.max(0, links.length - max) };
  }

  function buildGraph(facts, { prefix = '', max = 300 } = {}) {
    const matched = facts.filter((f) => f.key.startsWith(prefix));
    matched.sort((a, b) => b.lsn - a.lsn);
    const drawn = matched.slice(0, max);
    const input = new Set(facts.map((f) => f.key));
    const keys = new Set(drawn.map((f) => f.key));
    const nodes = [];
    const edges = [];
    const links = [];
    const nodeMap = new Map();
    const pairs = new Set();
    const directed = new Set();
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
      const edge = { from, to, type };
      if (type !== 'in') links.push(edge);
      if (type !== 'in' && type !== 'ref') {
        const id = pair(from, to);
        if (pairs.has(id)) return;
        pairs.add(id);
      }
      edges.push(edge);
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
    let missing = 0, partial = 0;
    for (const f of drawn) {
      const links = f.meta && Array.isArray(f.meta.relates_to) ? f.meta.relates_to : [];
      const seen = new Set();
      for (const key of links) {
        if (typeof key !== 'string' || key === f.key || seen.has(key)) continue;
        seen.add(key);
        if (!input.has(key)) { missing++; continue; }
        if (!keys.has(key)) continue;
        directed.add(f.key + '\0' + key);
        addEdge('fact:' + f.key, 'fact:' + key, 'relates');
      }
    }
    for (const f of drawn) {
      let cut = f.content.length > 20000;
      let end = Math.min(f.content.length, 20000);
      // Back past a key or issue number cut in half, so it can't match a shorter one.
      if (cut) while (end > 0 && /[\w/.#-]/.test(f.content[end])) end--;
      const content = f.content.slice(0, end);
      for (const target of drawn) {
        if (f.key === target.key || !target.key || directed.has(f.key + '\0' + target.key)) continue;
        if (!wholeKey(content, target.key)) continue;
        addEdge('fact:' + f.key, 'fact:' + target.key, 'mentions');
      }
      const group = groupOf(f.key);
      const seen = new Set();
      for (const match of content.matchAll(/(?<![\w/])#(\d{1,5})(?!\d)/g)) {
        if (seen.has(match[1])) continue;
        if (seen.size === 50) { cut = true; break; }
        seen.add(match[1]);
        const id = 'ref:' + group + '#' + match[1];
        if (!refs.has(id)) refs.set(id, { group, number: match[1], facts: new Set() });
        refs.get(id).facts.add(f.key);
      }
      if (cut) partial++;
    }
    const shared = [...refs].filter(([, ref]) => ref.facts.size >= 2)
      .sort(([a, x], [b, y]) => y.facts.size - x.facts.size || (a < b ? -1 : a > b ? 1 : 0));
    const refsLeft = Math.max(0, shared.length - 100);
    for (const [id, ref] of shared.slice(0, 100)) {
      addNode(id, 'ref', '#' + ref.number, ref.group);
      for (const key of ref.facts) addEdge('fact:' + key, id, 'ref');
    }
    return { nodes, edges, links, facts: drawn.length, left: matched.length - drawn.length, missing, refsLeft, partial };
  }

  function filterGraph(facts, folder) {
    if (folder !== ':' && folder !== 'repo/') return buildGraph(facts, { prefix: folder });
    const group = folder === ':' ? '' : folder;
    const matched = facts.filter((f) => groupOf(f.key) === group);
    const graph = buildGraph(matched);
    const input = new Set(facts.map((f) => f.key));
    const byKey = new Map(matched.map((f) => [f.key, f]));
    graph.missing = 0;
    for (const node of graph.nodes) {
      if (node.type !== 'fact') continue;
      const f = byKey.get(node.key);
      const links = f.meta && Array.isArray(f.meta.relates_to) ? f.meta.relates_to : [];
      const seen = new Set();
      for (const key of links) {
        if (typeof key !== 'string' || key === f.key || seen.has(key)) continue;
        seen.add(key);
        if (!input.has(key)) graph.missing++;
      }
    }
    return graph;
  }

  function layoutGraph(graph, { width = 1000, height = 640, steps = 200 } = {}) {
    const nodes = graph.nodes;
    const positions = nodes.map((_, i) => {
      const angle = i * 2.399963229728653;
      const radius = Math.sqrt(i + 1) * 12;
      return { x: Math.cos(angle) * radius, y: Math.sin(angle) * radius };
    });
    const indexes = new Map(nodes.map((node, i) => [node.id, i]));
    const edges = graph.edges.map((e) => [indexes.get(e.from), indexes.get(e.to), e.type === 'in' ? 0.15 : 1]);
    // A node with many links takes a smaller step for each, or it overshoots and never settles.
    const degree = nodes.map(() => 0);
    for (const [i, j] of edges) { degree[i]++; degree[j]++; }
    const share = degree.map((d) => Math.min(1, 20 / d));
    const frame = (v, size) => Math.max(20, Math.min(size - 20, v));
    if (positions.length > 1) {
      const iterations = Math.min(steps, Math.ceil(200 * (190 / Math.max(190, positions.length)) ** 2));
      for (let step = 0; step < iterations; step++) {
        const cooling = 1 - step / (iterations + 1);
        const moves = positions.map(() => ({ x: 0, y: 0 }));
        for (let i = 0; i < positions.length; i++) {
          const a = positions[i];
          for (let j = i + 1; j < positions.length; j++) {
            const b = positions[j];
            const dx = a.x - b.x || (i < j ? 0.01 : -0.01);
            const dy = a.y - b.y || 0.01;
            const d2 = Math.max(1, dx * dx + dy * dy);
            const force = 240 / (d2 * Math.sqrt(d2));
            moves[i].x += dx * force;
            moves[i].y += dy * force;
            moves[j].x -= dx * force;
            moves[j].y -= dy * force;
          }
          moves[i].x -= a.x * 0.008;
          moves[i].y -= a.y * 0.008;
        }
        for (const [i, j, strength] of edges) {
          const a = positions[i], b = positions[j];
          const dx = b.x - a.x, dy = b.y - a.y;
          const d = Math.hypot(dx, dy);
          if (!d) continue;
          const force = (d - 32) * 0.025 * strength;
          moves[i].x += dx / d * force * share[i];
          moves[i].y += dy / d * force * share[i];
          moves[j].x -= dx / d * force * share[j];
          moves[j].y -= dy / d * force * share[j];
        }
        for (let i = 0; i < positions.length; i++) {
          positions[i].x += moves[i].x * cooling;
          positions[i].y += moves[i].y * cooling;
        }
      }
    }
    const result = new Map();
    if (!positions.length) return result;
    if (positions.length === 1) {
      result.set(nodes[0].id, { x: width / 2, y: height / 2 });
      return result;
    }
    let minX = Infinity, maxX = -Infinity, minY = Infinity, maxY = -Infinity;
    for (const p of positions) {
      minX = Math.min(minX, p.x); maxX = Math.max(maxX, p.x);
      minY = Math.min(minY, p.y); maxY = Math.max(maxY, p.y);
    }
    const scale = Math.min((width - 40) / (maxX - minX || 1), (height - 40) / (maxY - minY || 1));
    for (let i = 0; i < positions.length; i++) {
      const p = positions[i];
      result.set(nodes[i].id, {
        x: frame(width / 2 + (p.x - (minX + maxX) / 2) * scale, width),
        y: frame(height / 2 + (p.y - (minY + maxY) / 2) * scale, height),
      });
    }
    return result;
  }

  globalThis.atticGraph = { groupOf, buildGraph, layoutGraph, filterGraph, pickLinks };
})();
