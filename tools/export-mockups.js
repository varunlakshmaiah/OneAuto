#!/usr/bin/env node
// The design canvases (.dc.html, which need their editor's runtime) as static HTML that opens in any browser:
// each board's renderVals() is run and its {{holes}}, <sc-for>, <sc-if> and <dc-import> expanded into plain HTML.
// Usage: node tools/export-mockups.js <out-dir> <name>=<canvas-project-dir>...
//   e.g. docker run --rm -v "$PWD":/w -v /path/to/canvases:/c -w /w node:22-alpine \
//          node tools/export-mockups.js docs/design/mockups themes=/c/themes/project settings=/c/settings/project
'use strict';
const fs = require('fs');
const path = require('path');

class DCLogic { constructor(props) { this.props = props; } }

// A hole's expression against a scope: `t.ground`, `it.top`, `true`.
const evalIn = (expr, scope) => new Function('s', `with (s) { return (${expr}); }`)(scope);
const hole = /\{\{\s*([^}]*?)\s*\}\}/g;
const fill = (text, scope) => text.replace(hole, (_, e) => { const v = evalIn(e, scope); return v == null ? '' : String(v); });
const attrs = (s) => Object.fromEntries([...s.matchAll(/([\w$-]+)="([^"]*)"/g)].map((m) => [m[1], m[2]]));
// An attribute that is one hole keeps its value's type (an object passed as a prop); anything else is text.
const value = (raw, scope) => { const m = /^\{\{\s*([^}]*?)\s*\}\}$/.exec(raw); return m ? evalIn(m[1], scope) : fill(raw, scope); };

// The template as a tree: text, and <sc-for>/<sc-if>/<dc-import> nodes with children.
function parse(src) {
  const root = { kids: [] };
  const stack = [root];
  const tag = /<(\/?)(sc-for|sc-if|dc-import)\b([^>]*)>/g;
  let at = 0;
  for (let m; (m = tag.exec(src));) {
    stack[stack.length - 1].kids.push(src.slice(at, m.index));
    at = tag.lastIndex;
    if (m[1]) {
      const done = stack.pop();
      if (done.tag !== m[2]) throw new Error(`</${m[2]}> closes <${done.tag}>`);
    } else {
      const node = { tag: m[2], attrs: attrs(m[3]), kids: [] };
      stack[stack.length - 1].kids.push(node);
      stack.push(node);
    }
  }
  if (stack.length !== 1) throw new Error(`<${stack[stack.length - 1].tag}> not closed`);
  root.kids.push(src.slice(at));
  return root;
}

function makeExpander(dir, heads) {
  const cache = {};
  const load = (name) => {
    if (cache[name]) return cache[name];
    const html = fs.readFileSync(path.join(dir, `${name}.dc.html`), 'utf8');
    const body = /<x-dc>([\s\S]*)<\/x-dc>/.exec(html)[1];
    const helmet = /<helmet>([\s\S]*?)<\/helmet>/.exec(body);
    if (helmet) (helmet[1].match(/<link[^>]*>|<style>[\s\S]*?<\/style>/g) || []).forEach((h) => heads.add(h.replace(/\s*\n\s*/g, '')));
    const script = /<script type="text\/x-dc"[^>]*>([\s\S]*?)<\/script>/.exec(html);
    const props = script && /data-props='([^']*)'/.exec(script[0]);
    const defaults = {};
    for (const [k, v] of Object.entries(props ? JSON.parse(props[1]) : {})) if (v && 'default' in v) defaults[k] = v.default;
    const Component = script ? new Function('DCLogic', `${script[1]}\nreturn Component;`)(DCLogic) : null;
    return (cache[name] = { tree: parse(body.replace(/<helmet>[\s\S]*?<\/helmet>/, '')), Component, defaults });
  };
  const expand = (node, scope) => node.kids.map((k) => {
    if (typeof k === 'string') return fill(k, scope);
    if (k.tag === 'sc-if') return value(k.attrs.value, scope) ? expand(k, scope) : '';
    if (k.tag === 'sc-for') return (value(k.attrs.list, scope) || []).map((it) => expand(k, { ...scope, [k.attrs.as]: it })).join('');
    const props = {};
    for (const [a, v] of Object.entries(k.attrs)) if (a !== 'name' && !a.startsWith('hint-')) props[a] = value(v, scope);
    return render(k.attrs.name, props);
  }).join('');
  const render = (name, props = {}) => {
    const c = load(name);
    const p = { ...c.defaults, ...props };
    return expand(c.tree, c.Component ? new c.Component(p).renderVals() : {});
  };
  return render;
}

const esc = (s) => s.replace(/&/g, '&amp;').replace(/</g, '&lt;');
const page = (title, heads, body) => `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>${esc(title)}</title>
${[...heads].join('\n')}
<style>
body{margin:0;background:#0B0D10;color:#E6E9EE;font-family:'Noto Sans',sans-serif}
.top{padding:24px 32px}.top a{color:#FFB020}
h1{font-family:'Chakra Petch',sans-serif;margin:0 0 8px}
h2{font-family:'Chakra Petch',sans-serif;font-weight:600;margin:40px 32px 12px}
.board{margin:0 32px;overflow:hidden;border:1px solid #2A2F36;border-radius:8px}
.board>div{transform-origin:0 0}
</style>
</head>
<body>
${body}
</body>
</html>
`;

// Boards shown at 960 px wide (half size); the page needs a wide window, as the canvases do.
const SCALE = 0.5;
function exportProject(outDir, name, dir) {
  const canvas = JSON.parse(fs.readFileSync(path.join(dir, 'canvas.json'), 'utf8'));
  const heads = new Set();
  const render = makeExpander(dir, heads);
  const pages = canvas.pages && canvas.pages.length ? canvas.pages : [{ id: undefined, name: '' }];
  let body = `<div class="top"><h1>${esc(canvas.title)}</h1><a href="index.html">All mockups</a></div>`;
  for (const p of pages) {
    if (p.name) body += `<h2 style="font-size:32px">${esc(p.name)}</h2>`;
    for (const file of canvas.order.filter((f) => canvas.boards[f].page === p.id)) {
      const b = canvas.boards[file];
      const html = render(file.replace(/\.dc\.html$/, ''));
      if (html.includes('{{')) throw new Error(`${file}: a hole was left`);
      body += `<h2>${esc(b.title)}</h2><div class="board" style="width:${b.w * SCALE}px;height:${b.h * SCALE}px">`
        + `<div style="width:${b.w}px;height:${b.h}px;transform:scale(${SCALE})">${html}</div></div>`;
    }
  }
  heads.delete('<style>body{margin:0}</style>');
  fs.writeFileSync(path.join(outDir, `${name}.html`), page(canvas.title, heads, body));
  return canvas.title;
}

const [outDir, ...projects] = process.argv.slice(2);
if (!outDir || !projects.length) throw new Error('usage: export-mockups.js <out-dir> <name>=<canvas-project-dir>...');
fs.mkdirSync(outDir, { recursive: true });
const links = projects.map((arg) => {
  const [name, dir] = arg.split('=');
  return `<li><a href="${name}.html">${esc(exportProject(outDir, name, dir))}</a></li>`;
});
fs.writeFileSync(path.join(outDir, 'index.html'), page('OneAuto design mockups', [],
  `<div class="top"><h1>OneAuto design mockups</h1><p>The approved design canvases, exported as static HTML by tools/export-mockups.js. The UI code (crates/oneauto/ui) is the reference; these show the intent.</p><ul>${links.join('')}</ul></div>`));
