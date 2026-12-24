// Trusted one-shot driver, with no npm dependencies or browser traces.
import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {once} from 'node:events';
import {cpSync, mkdirSync, readdirSync} from 'node:fs';
import {createInterface} from 'node:readline';
import {setTimeout as delay} from 'node:timers/promises';

const origin = 'https://ingress:8443';
const browserRoot = '/ms-playwright';
const builds = readdirSync(browserRoot).filter(name => /^chromium-[0-9]+$/.test(name));
assert.equal(builds.length, 1);
const chrome = `${browserRoot}/${builds[0]}/chrome-linux64/chrome`;
const home = '/work/home';
mkdirSync(home, {mode: 0o700});

async function browser(profile, observe, task) {
  const child = spawn(chrome, ['--headless=new', '--remote-debugging-pipe', '--no-first-run',
    '--no-default-browser-check', '--disable-background-networking', '--no-proxy-server',
    '--renderer-process-limit=2', '--num-raster-threads=2',
    `--user-data-dir=/work/${profile}`, 'about:blank'], {
    stdio: ['ignore', 'ignore', 'ignore', 'pipe', 'pipe'],
    env: {PATH: '/usr/bin:/bin', HOME: home, TMPDIR: '/work', XDG_RUNTIME_DIR: home},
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
      observe(message);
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
    const {targetId} = await call('Target.createTarget', {url: 'about:blank'});
    const {sessionId} = await call('Target.attachToTarget', {targetId, flatten: true});
    await task((method, params) => call(method, params, sessionId));
    await call('Browser.close');
    assert.equal(await stopped, 0);
  } finally {
    if (!done) child.kill('SIGKILL');
    await stopped;
  }
}

const q = JSON.stringify;
const input = createInterface({input: process.stdin, crlfDelay: Infinity})[Symbol.asyncIterator]();
async function receive() {
  const {value, done} = await input.next();
  assert.ok(!done && value.length <= 1024);
  return JSON.parse(value);
}
const report = stage => console.log(stage);
let stage = 'untrusted certificate';
try {
  await browser('untrusted', () => {}, async page => {
    const result = await page('Page.navigate', {url: origin + '/health'});
    assert.ok(result.errorText === 'net::ERR_CERT_AUTHORITY_INVALID');
  });
  // Chrome uses the pre-existing legacy NSS path on Linux, including on
  // builds whose default for new databases is under .local/share/pki.
  mkdirSync(home + '/.pki', {mode: 0o700, recursive: true});
  cpSync('/fixture/nssdb', home + '/.pki/nssdb', {recursive: true});
  report('browser-untrusted-denied');
  const {run, head, digest, reviewer, denied} = await receive();
  for (const value of [reviewer, denied, digest]) assert.ok(/^[a-f0-9]{64}$/.test(value));
  assert.ok(/^[a-f0-9-]{36}$/.test(run) && /^[a-f0-9]{40}$/.test(head));
  const runUrl = `${origin}/v1/runs/${run}`;
  const catalog = runUrl + '/review-evidence';
  const exactImage = `${catalog}/80/${head}/review.png`;
  const operations = `${origin}/operations?run=${run}`;
  const watched = new Map();
  const responses = [];
  const secrets = [reviewer, denied, digest, 'iVBORw0KGgo'];
  let leak = false;
  let runLoaded = false;

  function observe({method, params}) {
    if (['Runtime.consoleAPICalled', 'Runtime.exceptionThrown', 'Log.entryAdded'].includes(method) &&
        secrets.some(secret => JSON.stringify(params).includes(secret))) leak = true;
    if (method === 'Network.responseReceived' && params.response.url === runUrl &&
        params.response.status === 200 && params.response.securityState === 'secure') runLoaded = true;
    if (method === 'Network.requestWillBeSent') {
      const {url, method: verb, headers} = params.request;
      if (url.startsWith('blob:' + origin + '/')) return;
      const review = url === catalog || url === exactImage;
      const auth = Object.entries(headers).find(([key]) => key.toLowerCase() === 'authorization');
      // The bearer must never ride a navigation, URL, referer, or ordinary API request.
      if (!url.startsWith(origin + '/') || verb !== 'GET' || params.redirectResponse ||
          [reviewer, denied, digest, 'review.png'].some(secret =>
            (url !== exactImage || secret !== 'review.png') && url.includes(secret)) ||
          (review ? !['Bearer ' + reviewer, 'Bearer ' + denied].includes(auth?.[1]) : !!auth) ||
          Object.entries(headers).some(([key, value]) => key.toLowerCase() !== 'authorization' &&
            [reviewer, denied, digest, 'review.png'].some(secret => String(value).includes(secret)))) leak = true;
      if (review) watched.set(params.requestId, url);
    }
    if (method === 'Network.responseReceived' && watched.has(params.requestId)) {
      const {status, securityState, headers, fromDiskCache, fromServiceWorker} = params.response;
      const field = key => Object.entries(headers).find(([name]) => name.toLowerCase() === key)?.[1];
      if (securityState !== 'secure' || fromDiskCache || fromServiceWorker ||
          field('cache-control') !== 'private, no-store' ||
          ['etag', 'last-modified', 'age', 'location'].some(key => field(key))) leak = true;
      responses.push({url: watched.get(params.requestId), status});
    }
    if (method === 'Network.requestServedFromCache' && watched.has(params.requestId)) leak = true;
  }

  await browser('trusted', observe, async page => {
    async function evaluate(expression, awaitPromise = false) {
      const {result, exceptionDetails} = await page('Runtime.evaluate', {
        expression, awaitPromise, returnByValue: true,
      });
      if (exceptionDetails) throw new Error('browser assertion failed');
      return result.value;
    }
    async function waitFor(expression, ms = 10_000) {
      const until = Date.now() + ms;
      while (Date.now() < until) {
        const value = await evaluate(expression);
        if (value) return value;
        await delay(75);
      }
      throw new Error('browser condition timed out');
    }
    async function click(label) {
      const point = await waitFor(`(() => {
        const button = [...document.querySelectorAll('.private-review button')].find(
          el => el.textContent === ${q(label)} && !el.disabled);
        if (!button) return false;
        button.scrollIntoView({block: 'center'});
        const {x, y, width, height} = button.getBoundingClientRect();
        const point = {x: x + width / 2, y: y + height / 2};
        return button.contains(document.elementFromPoint(point.x, point.y)) && point;
      })()`);
      for (const type of ['mousePressed', 'mouseReleased']) {
        await page('Input.dispatchMouseEvent', {type, ...point, button: 'left', clickCount: 1});
      }
    }
    const panel = "document.querySelector('.private-review')";
    const locked = `${panel}?.querySelector('input[type=password]')?.value === '' &&
      !${panel}?.querySelector('img') && !${panel}?.innerText.includes('review.png')`;
    const unavailable = `${locked} && ${panel}.innerText.includes('Screenshots are unavailable')`;
    async function noPersistence() {
      assert.ok(!leak);
      assert.ok(await evaluate(`(async () => {
        const surfaces = [location.href, document.referrer, document.cookie, document.documentElement.outerHTML,
          JSON.stringify(history.state), JSON.stringify(localStorage), JSON.stringify(sessionStorage),
          JSON.stringify((await indexedDB.databases()).map(db => db.name)),
          JSON.stringify(await caches.keys())];
        const ordinary = document.documentElement.cloneNode(true);
        ordinary.querySelector('.private-review')?.remove();
        return location.href === ${q(operations)} && isSecureContext &&
          ![ordinary.outerHTML, ...surfaces.filter((_, i) => i !== 3)].some(
            surface => surface.includes('review.png') || surface.includes('blob:' + location.origin)) &&
          !${q(secrets)}.some(secret => surfaces.some(surface => surface.includes(secret)));
      })()`, true));
    }
    async function unlock(token) {
      await evaluate(`${panel}.querySelector('input[type=password]').focus()`);
      await page('Input.insertText', {text: token});
      await click('Unlock screenshots');
    }
    async function openExact() {
      await unlock(reviewer);
      await waitFor(`${panel}?.innerText.includes(${q('fixture/repo#80 at ' + head)})`);
      assert.ok(await evaluate(`!${panel}.querySelector('input') && !${panel}.querySelector('img')`));
      await click('View review.png');
      const url = await waitFor(`(() => {
        const img = ${panel}?.querySelector('img[alt="review.png"]');
        return img?.complete && img.naturalWidth > 0 && img.naturalHeight > 0 && img.src;
      })()`);
      assert.ok(url.startsWith('blob:' + origin + '/'));
      assert.ok(await evaluate(`(async () => {
        const bytes = await (await fetch(${q(url)})).arrayBuffer();
        const hash = Array.from(new Uint8Array(await crypto.subtle.digest('SHA-256', bytes)),
          byte => byte.toString(16).padStart(2, '0')).join('');
        return hash === ${q(digest)};
      })()`, true));
      await noPersistence();
      return url;
    }
    async function cleared(url) {
      await waitFor(unavailable, 27_000);
      assert.ok(await evaluate(`fetch(${q(url)}).then(() => false, () => true)`, true));
      await noPersistence();
    }
    function saw(url, status, count) {
      assert.ok(responses.filter(r => r.url === url && r.status === status).length >= count);
    }

    stage = 'renderer sandbox';
    assert.ok(!(await page('Page.navigate', {url: 'chrome://sandbox/'})).errorText);
    await waitFor(String.raw`location.protocol === 'chrome:' &&
      /PID namespaces\s+Yes/i.test(document.body?.innerText) &&
      /Seccomp-BPF sandbox\s+Yes/i.test(document.body?.innerText)`);
    stage = 'review page JS and real API';
    await page('Network.enable');
    await page('Runtime.enable');
    await page('Log.enable');
    stage = 'trusted HTTPS navigation';
    assert.ok(!(await page('Page.navigate', {url: operations})).errorText);
    stage = 'review page JS and real API';
    await waitFor(`document.querySelector('h1')?.innerText === 'Operations' && ${locked}`);
    stage = 'verified Run response and locked state';
    assert.ok(runLoaded);
    assert.equal(responses.length, 0);
    await noPersistence();

    stage = 'foreign grant';
    await unlock(denied);
    await waitFor(unavailable);
    saw(catalog, 404, 1);
    assert.ok(!responses.some(r => r.url === exactImage));
    await noPersistence();

    stage = 'exact authorized screenshot';
    const first = await openExact();
    saw(catalog, 200, 1);
    saw(exactImage, 200, 1);
    report('browser-exact-opened');

    stage = 'stale head on live recheck';
    assert.equal(await receive(), 'stale');
    await cleared(first);
    saw(catalog, 404, 2);
    report('browser-stale-cleared');

    stage = 'restored exact screenshot';
    assert.equal(await receive(), 'restored');
    const second = await openExact();
    saw(exactImage, 200, 2);
    report('browser-restored-opened');

    stage = 'revoked grant on live recheck';
    assert.equal(await receive(), 'revoked');
    await cleared(second);
    saw(catalog, 404, 3);
    await unlock(reviewer);
    await waitFor(unavailable);
    saw(catalog, 404, 4);
    await noPersistence();
  });
  report('browser-revoked-cleared');
} catch {
  // CDP evaluations may contain tokens; never print assertion payloads or raw diagnostics.
  console.error('Chromium verification failed: ' + stage);
  process.exitCode = 1;
} finally {
  process.stdin.destroy();
}
