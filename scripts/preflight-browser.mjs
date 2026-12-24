// Trusted one-shot fixture, loaded from the operator checkout (no npm dependencies).
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {once} from 'node:events';
import {createHash} from 'node:crypto';
import {lstatSync, readdirSync, readFileSync} from 'node:fs';
import {createServer} from 'node:http';
import {setTimeout as delay} from 'node:timers/promises';

const hash = data => createHash('sha256').update(data).digest('hex');
const manifest = process.env.BUILD_MANIFEST;
assert.equal(hash(manifest), process.env.BUILD_MANIFEST_SHA256);
const {version, files} = JSON.parse(manifest);
assert.equal(version, 'build-browser-dist-v1');

// Verify the complete mounted file set and retain only the verified bytes.
const assets = new Map();
function verifyDist(path = '', remaining = new Set(Object.keys(files))) {
  const root = '/dist/' + path;
  assert.equal(lstatSync(root).mode, 0o40555);
  for (const child of readdirSync(root)) {
    const key = path + child;
    const st = lstatSync('/dist/' + key);
    if (st.isDirectory()) {
      assert.ok([...remaining].some(name => name.startsWith(key + '/')));
      verifyDist(key + '/', remaining);
    } else {
      assert.ok(remaining.delete(key));
      assert.equal(st.mode, 0o100444);
      assert.equal(st.nlink, 1);
      assert.equal(st.size, files[key].bytes);
      const data = readFileSync('/dist/' + key);
      assert.equal(hash(data), files[key].sha256);
      assets.set(key, data);
    }
  }
  if (path === '') assert.equal(remaining.size, 0);
}
verifyDist();
assert.ok(assets.get('index.html').length);

const server = createServer((req, res) => {
  // Fixed localhost fixture API; no proxy, external service or credential.
  const route = (req.url ?? '').split('?')[0];
  if (req.method !== 'GET') {
    res.writeHead(405).end();
    return;
  }
  if (route.startsWith('/v1/')) {
    const fixture = {
      '/v1/discord/connections': {connections: []},
      '/v1/runs': {runs: []},
      '/v1/approvals': {approvals: [], discord_human_gates: [], github_merges: [], pull_request_gates: []},
    };
    res.writeHead(200, {'Content-Type': 'application/json', 'Cache-Control': 'no-store'})
      .end(JSON.stringify(fixture[route] ?? {status: 'not_configured'}));
    return;
  }
  const key = route === '/' ? 'index.html' : route.slice(1);
  const body = assets.get(key);
  if (!body) {
    res.writeHead(404).end();
    return;
  }
  const type = key.endsWith('.html') ? 'text/html' : key.endsWith('.js') ? 'text/javascript' :
    key.endsWith('.css') ? 'text/css' : 'application/octet-stream';
  res.writeHead(200, {'Content-Type': type, 'X-Content-Type-Options': 'nosniff',
    'Cache-Control': 'no-store', 'Content-Security-Policy': "default-src 'self'; object-src 'none'; base-uri 'none'"})
    .end(body);
});
server.listen(0, '127.0.0.1');
await once(server, 'listening');
const origin = `http://127.0.0.1:${server.address().port}`;
const browserRoot = '/ms-playwright';
const builds = readdirSync(browserRoot).filter(name => /^chromium-[0-9]+$/.test(name));
assert.equal(builds.length, 1);
const chrome = `${browserRoot}/${builds[0]}/chrome-linux64/chrome`;
// The native trial has a tight task ceiling; retain Chromium's multiprocess sandbox.
const concurrency = process.env.BROWSER_NATIVE === '1'
  ? ['--renderer-process-limit=2', '--num-raster-threads=2'] : [];
const child = spawn(chrome, ['--headless=new', '--remote-debugging-pipe', '--no-first-run',
  '--no-default-browser-check', '--disable-background-networking', '--no-proxy-server',
  ...concurrency, '--user-data-dir=/work/chromium', 'about:blank'], {
  stdio: ['ignore', 'ignore', 'ignore', 'pipe', 'pipe'],
  env: {PATH: '/usr/bin:/bin', HOME: '/work/home', TMPDIR: '/work', XDG_RUNTIME_DIR: '/work/home'},
});

let serial = 0, pending, done = false, buffer = Buffer.alloc(0);
const stopped = once(child, 'close').then(([code]) => {
  done = true;
  pending?.reject(new Error('Chromium exited before command completion'));
  return code;
});
stopped.catch(error => { done = true; pending?.reject(error); });
child.stdio[3].on('error', error => pending?.reject(error));
child.stdio[4].on('error', error => pending?.reject(error));
child.stdio[4].on('data', chunk => {
  buffer = Buffer.concat([buffer, chunk]);
  assert.ok(buffer.length <= 1024 * 1024, 'CDP response exceeded cap');
  let end;
  while ((end = buffer.indexOf(0)) !== -1) {
    const message = JSON.parse(buffer.toString('utf8', 0, end));
    buffer = buffer.subarray(end + 1);
    if (pending && message.id === pending.id) {
      const call = pending;
      pending = undefined;
      if (message.error) call.reject(new Error('CDP command rejected'));
      else call.resolve(message.result);
    }
  }
});
function call(method, params = {}, sessionId) {
  assert.ok(!done && !pending);
  const id = ++serial;
  return new Promise((resolve, reject) => {
    pending = {id, resolve, reject};
    child.stdio[3].write(JSON.stringify({id, method, params, sessionId}) + '\0');
  });
}
try {
  const {product} = await call('Browser.getVersion');
  assert.match(product, /^(?:Headless)?Chrome\/[0-9]+(?:\.[0-9]+){3}$/);
  const {targetId} = await call('Target.createTarget', {url: 'about:blank'});
  const {sessionId} = await call('Target.attachToTarget', {targetId, flatten: true});
  const page = (method, params) => call(method, params, sessionId);
  async function waitFor(stage, expression) {
    const deadline = Date.now() + 10_000;
    while (Date.now() < deadline) {
      const {result, exceptionDetails} = await page('Runtime.evaluate', {
        expression, returnByValue: true,
      });
      if (!exceptionDetails && result.value) return result.value;
      await delay(50);
    }
    throw new Error('rendered assertion timed out: ' + stage);
  }
  assert.ok(!(await page('Page.navigate', {url: 'chrome://sandbox/'})).errorText);
  await waitFor('sandbox', `location.protocol === 'chrome:' &&
    /PID namespaces\\s+Yes/i.test(document.body?.innerText) &&
    /Seccomp-BPF sandbox\\s+Yes/i.test(document.body?.innerText)`);
  assert.ok(!(await page('Page.navigate', {url: origin + '/'})).errorText);
  const point = await waitFor('operations', `(() => {
    if (location.origin !== ${JSON.stringify(origin)} ||
        document.querySelector('h1')?.innerText !== 'Operations') return false;
    const link = document.querySelector('nav[aria-label="Primary"] a[href="/automation"]');
    if (link?.innerText !== 'Automation' || link.hasAttribute('aria-current')) return false;
    const {x, y, width, height} = link.getBoundingClientRect();
    const point = {x: x + width / 2, y: y + height / 2};
    if (!link.contains(document.elementFromPoint(point.x, point.y))) return false;
    document.documentElement.dataset.probeDocument = 'same';
    return point;
  })()`);
  for (const type of ['mousePressed', 'mouseReleased']) {
    await page('Input.dispatchMouseEvent', {type, ...point, button: 'left', clickCount: 1});
  }
  await waitFor('automation', `location.pathname === '/automation' &&
    document.documentElement.dataset.probeDocument === 'same' &&
    document.querySelector('h1')?.innerText === 'Automation' &&
    document.querySelector('nav a[href="/automation"]')?.getAttribute('aria-current') === 'page' &&
    !document.querySelector('nav a[href="/"]')?.hasAttribute('aria-current')`);
  await call('Browser.close');
  assert.equal(await stopped, 0);
  verifyDist();
  console.log(product);
} finally {
  if (!done) child.kill('SIGKILL');
  await stopped;
  server.closeAllConnections();
  await new Promise(resolve => server.close(resolve));
}
