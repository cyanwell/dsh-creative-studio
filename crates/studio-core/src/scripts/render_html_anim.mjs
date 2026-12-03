#!/usr/bin/env node
/**
 * Deterministic headless Chromium/Edge HTML/CSS/Canvas/SVG frame renderer.
 * Zero external npm dependencies — requires Node 22+ (native WebSocket) + Edge/Chrome + FFmpeg.
 */

import { spawn } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

function fail(message, detail = null) {
  const payload = detail ? `${message}: ${detail}` : message;
  process.stderr.write(`${payload}\n`);
  process.exit(1);
}

function emitProgress(percent) {
  const clamped = Math.max(0, Math.min(100, Math.round(percent)));
  process.stdout.write(`${JSON.stringify({ progress: clamped })}\n`);
}

function parseArgs(argv) {
  const opts = {
    html: null,
    out: null,
    width: 1280,
    height: 720,
    fps: 30,
    durationMs: 4000,
    format: 'mp4',
    transparent: false,
    browser: null,
    ffmpeg: process.env.STUDIO_FFMPEG || process.env.FFMPEG_PATH || 'ffmpeg',
  };

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    const next = () => {
      if (i + 1 >= argv.length) {
        fail(`Missing value for ${arg}`);
      }
      i += 1;
      return argv[i];
    };

    switch (arg) {
      case '--html':
        opts.html = next();
        break;
      case '--out':
        opts.out = next();
        break;
      case '--width':
        opts.width = Number.parseInt(next(), 10);
        break;
      case '--height':
        opts.height = Number.parseInt(next(), 10);
        break;
      case '--fps':
        opts.fps = Number.parseInt(next(), 10);
        break;
      case '--duration-ms':
        opts.durationMs = Number.parseInt(next(), 10);
        break;
      case '--format':
        opts.format = next().toLowerCase();
        break;
      case '--transparent':
        opts.transparent = true;
        break;
      case '--browser':
        opts.browser = next();
        break;
      case '--ffmpeg':
        opts.ffmpeg = next();
        break;
      default:
        if (arg.startsWith('--transparent=')) {
          const val = arg.slice('--transparent='.length).toLowerCase();
          opts.transparent = val === '1' || val === 'true' || val === 'yes';
        } else {
          fail(`Unknown argument: ${arg}`);
        }
        break;
    }
  }

  if (!opts.html) fail('Missing required argument --html');
  if (!opts.out) fail('Missing required argument --out');
  if (!Number.isInteger(opts.width) || opts.width < 64 || opts.width > 1920 || opts.width % 2 !== 0) {
    fail('Invalid --width: must be an even integer in 64..=1920');
  }
  if (!Number.isInteger(opts.height) || opts.height < 64 || opts.height > 1920 || opts.height % 2 !== 0) {
    fail('Invalid --height: must be an even integer in 64..=1920');
  }
  if (!Number.isInteger(opts.fps) || opts.fps < 10 || opts.fps > 60) {
    fail('Invalid --fps: must be an integer in 10..=60');
  }
  if (!Number.isInteger(opts.durationMs) || opts.durationMs < 500 || opts.durationMs > 30000) {
    fail('Invalid --duration-ms: must be an integer in 500..=30000');
  }
  if (opts.format !== 'mp4' && opts.format !== 'webm') {
    fail("Invalid --format: must be 'mp4' or 'webm'");
  }

  const totalFrames = Math.max(1, Math.ceil((opts.durationMs / 1000) * opts.fps));
  if (totalFrames > 900) {
    fail(`Total frame count (${totalFrames}) exceeds maximum of 900`);
  }

  const resolvedHtml = path.resolve(opts.html);
  if (!fs.existsSync(resolvedHtml) || !fs.statSync(resolvedHtml).isFile()) {
    fail(`HTML input file not found: ${resolvedHtml}`);
  }

  return {
    ...opts,
    html: resolvedHtml,
    out: path.resolve(opts.out),
    totalFrames,
  };
}

function resolveBrowserPath(explicitPath) {
  const candidates = [];
  if (explicitPath) candidates.push(explicitPath);
  if (process.env.STUDIO_BROWSER) candidates.push(process.env.STUDIO_BROWSER);
  if (process.env.CHROME_PATH) candidates.push(process.env.CHROME_PATH);

  if (process.platform === 'win32') {
    const localAppData = process.env.LOCALAPPDATA || '';
    candidates.push(
      'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe',
      'C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe',
      'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe',
      'C:\\Program Files (x86)\\Google\\Chrome\\Application\\chrome.exe',
    );
    if (localAppData) {
      candidates.push(
        path.join(localAppData, 'Microsoft', 'Edge', 'Application', 'msedge.exe'),
        path.join(localAppData, 'Google', 'Chrome', 'Application', 'chrome.exe'),
      );
    }
  } else if (process.platform === 'darwin') {
    candidates.push(
      '/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge',
      '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
      '/Applications/Chromium.app/Contents/MacOS/Chromium',
    );
  } else {
    candidates.push(
      '/usr/bin/microsoft-edge',
      '/usr/bin/google-chrome',
      '/usr/bin/chromium',
      '/usr/bin/chromium-browser',
    );
  }

  for (const candidate of candidates) {
    if (candidate && fs.existsSync(candidate)) {
      return candidate;
    }
  }

  // Fallback: check PATH entries
  const pathEnv = process.env.PATH || '';
  const names = process.platform === 'win32'
    ? ['msedge.exe', 'chrome.exe', 'chromium.exe']
    : ['microsoft-edge', 'google-chrome', 'chromium', 'chromium-browser'];
  for (const dir of pathEnv.split(path.delimiter)) {
    if (!dir) continue;
    for (const name of names) {
      const full = path.join(dir, name);
      if (fs.existsSync(full)) return full;
    }
  }

  fail('No Chromium/Edge browser executable found (pass --browser or install Microsoft Edge / Chrome)');
}

function launchBrowser(browserPath, width, height, profileDir) {
  return new Promise((resolve, reject) => {
    const args = [
      '--headless=new',
      '--disable-gpu-sandbox',
      '--no-first-run',
      '--no-default-browser-check',
      '--disable-background-networking',
      '--disable-extensions',
      '--disable-sync',
      '--disable-translate',
      '--metrics-recording-only',
      '--mute-audio',
      '--hide-scrollbars',
      '--disable-renderer-backgrounding',
      '--disable-background-timer-throttling',
      '--disable-backgrounding-occluded-windows',
      '--run-all-compositor-stages-before-draw',
      '--remote-debugging-port=0',
      `--window-size=${width},${height}`,
      `--user-data-dir=${profileDir}`,
      'about:blank',
    ];

    const proc = spawn(browserPath, args, {
      stdio: ['ignore', 'ignore', 'pipe'],
      windowsHide: true,
    });

    let settled = false;
    let stderrBuf = '';

    const timer = setTimeout(() => {
      if (!settled) {
        settled = true;
        try { proc.kill('SIGKILL'); } catch {}
        reject(new Error(`Timed out waiting for DevTools endpoint. stderr: ${stderrBuf.slice(-512)}`));
      }
    }, 20000);

    proc.on('error', (err) => {
      if (!settled) {
        settled = true;
        clearTimeout(timer);
        reject(new Error(`Failed to spawn browser (${browserPath}): ${err.message}`));
      }
    });

    proc.on('exit', (code, signal) => {
      if (!settled) {
        settled = true;
        clearTimeout(timer);
        reject(
          new Error(
            `Browser exited prematurely (code=${code}, signal=${signal}). stderr: ${stderrBuf.slice(-512)}`,
          ),
        );
      }
    });

    proc.stderr.on('data', (chunk) => {
      const text = chunk.toString('utf8');
      stderrBuf += text;
      if (stderrBuf.length > 16384) {
        stderrBuf = stderrBuf.slice(-16384);
      }
      if (!settled) {
        const match = stderrBuf.match(/DevTools listening on (ws:\/\/(?:127\.0\.0\.1|localhost|\[::1\]):\d+\/[^\s\r\n]+)/);
        if (match) {
          settled = true;
          clearTimeout(timer);
          resolve({ proc, wsUrl: match[1] });
        }
      }
    });
  });
}

class CdpClient {
  constructor(ws) {
    this.ws = ws;
    this.nextId = 1;
    this.pending = new Map();
    this.listeners = new Map();
    this.closed = false;

    ws.addEventListener('message', (event) => {
      let msg;
      try {
        const raw = typeof event.data === 'string'
          ? event.data
          : Buffer.from(event.data).toString('utf8');
        msg = JSON.parse(raw);
      } catch {
        return;
      }

      if (typeof msg.id === 'number') {
        const entry = this.pending.get(msg.id);
        if (entry) {
          this.pending.delete(msg.id);
          clearTimeout(entry.timer);
          if (msg.error) {
            entry.reject(new Error(`CDP ${entry.method} failed: ${msg.error.message || JSON.stringify(msg.error)}`));
          } else {
            entry.resolve(msg.result ?? {});
          }
        }
        return;
      }

      if (msg.method) {
        const handlers = this.listeners.get(msg.method);
        if (handlers) {
          for (const handler of [...handlers]) {
            try {
              handler(msg.params ?? {}, msg.sessionId);
            } catch {}
          }
        }
      }
    });

    const handleClose = (reason) => {
      if (this.closed) return;
      this.closed = true;
      for (const [, entry] of this.pending) {
        clearTimeout(entry.timer);
        entry.reject(new Error(`CDP connection closed while awaiting ${entry.method}: ${reason}`));
      }
      this.pending.clear();
    };

    ws.addEventListener('close', (ev) => handleClose(`code=${ev.code}`));
    ws.addEventListener('error', () => handleClose('socket error'));
  }

  static connect(wsUrl, timeoutMs = 15000) {
    if (typeof WebSocket !== 'function') {
      return Promise.reject(new Error('Global WebSocket is unavailable — Node 22+ is required'));
    }
    return new Promise((resolve, reject) => {
      const ws = new WebSocket(wsUrl);
      let settled = false;
      const timer = setTimeout(() => {
        if (!settled) {
          settled = true;
          try { ws.close(); } catch {}
          reject(new Error(`Timed out connecting to CDP WebSocket: ${wsUrl}`));
        }
      }, timeoutMs);

      ws.addEventListener('open', () => {
        if (!settled) {
          settled = true;
          clearTimeout(timer);
          resolve(new CdpClient(ws));
        }
      });

      ws.addEventListener('error', () => {
        if (!settled) {
          settled = true;
          clearTimeout(timer);
          reject(new Error(`WebSocket connection failed: ${wsUrl}`));
        }
      });
    });
  }

  send(method, params = {}, sessionId = undefined, timeoutMs = 30000) {
    if (this.closed) {
      return Promise.reject(new Error(`Cannot send ${method}: CDP connection is closed`));
    }
    const id = this.nextId;
    this.nextId += 1;

    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error(`CDP ${method} timed out after ${timeoutMs}ms`));
      }, timeoutMs);

      this.pending.set(id, { resolve, reject, timer, method });
      const payload = sessionId ? { id, method, params, sessionId } : { id, method, params };
      try {
        this.ws.send(JSON.stringify(payload));
      } catch (err) {
        this.pending.delete(id);
        clearTimeout(timer);
        reject(err);
      }
    });
  }

  onEvent(method, handler) {
    let set = this.listeners.get(method);
    if (!set) {
      set = new Set();
      this.listeners.set(method, set);
    }
    set.add(handler);
    return () => set.delete(handler);
  }

  waitForEvent(method, predicate = () => true, timeoutMs = 15000) {
    return new Promise((resolve, reject) => {
      let off = () => {};
      const timer = setTimeout(() => {
        off();
        reject(new Error(`Timed out waiting for CDP event ${method}`));
      }, timeoutMs);

      off = this.onEvent(method, (params, sessionId) => {
        if (predicate(params, sessionId)) {
          clearTimeout(timer);
          off();
          resolve({ params, sessionId });
        }
      });
    });
  }

  close() {
    this.closed = true;
    try {
      this.ws.close();
    } catch {}
  }
}

async function terminateBrowser(proc) {
  if (!proc || proc.exitCode !== null || proc.killed) return;
  await new Promise((resolve) => {
    let done = false;
    const finish = () => {
      if (!done) {
        done = true;
        clearTimeout(killTimer);
        resolve();
      }
    };
    proc.once('exit', finish);
    try {
      proc.kill();
    } catch {
      finish();
      return;
    }
    const killTimer = setTimeout(() => {
      try {
        proc.kill('SIGKILL');
      } catch {}
      finish();
    }, 2000);
  });
}

function runFfmpeg(ffmpegPath, args) {
  return new Promise((resolve, reject) => {
    const proc = spawn(ffmpegPath, args, {
      stdio: ['ignore', 'ignore', 'pipe'],
      windowsHide: true,
    });
    let stderr = '';
    proc.stderr.on('data', (chunk) => {
      stderr += chunk.toString('utf8');
      if (stderr.length > 8192) {
        stderr = stderr.slice(-8192);
      }
    });
    proc.on('error', (err) => {
      reject(new Error(`Failed to spawn ffmpeg (${ffmpegPath}): ${err.message}`));
    });
    proc.on('close', (code) => {
      if (code === 0) {
        resolve();
      } else {
        reject(new Error(`ffmpeg exited with code ${code}: ${stderr.trim().slice(-512)}`));
      }
    });
  });
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  const browserPath = resolveBrowserPath(opts.browser);
  const tempRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'studio-html-anim-'));
  const profileDir = path.join(tempRoot, 'profile');
  const framesDir = path.join(tempRoot, 'frames');
  fs.mkdirSync(profileDir, { recursive: true });
  fs.mkdirSync(framesDir, { recursive: true });

  let browserProc = null;
  let cdp = null;

  try {
    emitProgress(2);
    const launched = await launchBrowser(browserPath, opts.width, opts.height, profileDir);
    browserProc = launched.proc;
    cdp = await CdpClient.connect(launched.wsUrl);

    const { targetId } = await cdp.send('Target.createTarget', {
      url: 'about:blank',
    });
    const { sessionId } = await cdp.send('Target.attachToTarget', {
      targetId,
      flatten: true,
    });

    await cdp.send('Page.enable', {}, sessionId);
    await cdp.send('Runtime.enable', {}, sessionId);

    // Block all external network navigation & subresource requests; allow only file:// and data:
    await cdp.send(
      'Fetch.enable',
      {
        patterns: [
          { urlPattern: 'http://*' },
          { urlPattern: 'https://*' },
          { urlPattern: 'ws://*' },
          { urlPattern: 'wss://*' },
          { urlPattern: 'ftp://*' },
        ],
      },
      sessionId,
    );
    cdp.onEvent('Fetch.requestPaused', (params, evSessionId) => {
      if (evSessionId !== sessionId) return;
      const url = params?.request?.url ?? '';
      const allowed = url.startsWith('file://') || url.startsWith('data:');
      const method = allowed ? 'Fetch.continueRequest' : 'Fetch.failRequest';
      const payload = allowed
        ? { requestId: params.requestId }
        : { requestId: params.requestId, errorReason: 'BlockedByClient' };
      cdp.send(method, payload, sessionId).catch(() => {});
    });

    await cdp.send(
      'Emulation.setDeviceMetricsOverride',
      {
        width: opts.width,
        height: opts.height,
        deviceScaleFactor: 1,
        mobile: false,
        screenWidth: opts.width,
        screenHeight: opts.height,
      },
      sessionId,
    );

    if (opts.transparent) {
      await cdp.send(
        'Emulation.setDefaultBackgroundColorOverride',
        { color: { r: 0, g: 0, b: 0, a: 0 } },
        sessionId,
      );
    }

    const fileUrl = pathToFileURL(opts.html).href;
    const loadedPromise = cdp.waitForEvent(
      'Page.loadEventFired',
      (_params, evSessionId) => evSessionId === sessionId,
      15000,
    );
    const navResult = await cdp.send('Page.navigate', { url: fileUrl }, sessionId);
    if (navResult.errorText) {
      throw new Error(`Failed to navigate to HTML file: ${navResult.errorText}`);
    }
    await loadedPromise;

    // Wait briefly for local fonts & initial layout to settle
    await cdp.send(
      'Runtime.evaluate',
      {
        expression: `(async () => {
          if (document.fonts && document.fonts.ready) {
            await Promise.race([
              document.fonts.ready,
              new Promise((r) => setTimeout(r, 1200)),
            ]);
          }
          await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
          return true;
        })()`,
        awaitPromise: true,
        returnByValue: true,
      },
      sessionId,
    );

    let lastReportedDecile = 0;

    for (let frame = 0; frame < opts.totalFrames; frame += 1) {
      const tMs = Math.round((frame * 1000) / opts.fps);
      const evalResult = await cdp.send(
        'Runtime.evaluate',
        {
          expression: `(async () => {
            const tMs = ${tMs};
            const frame = ${frame};
            const total = ${opts.totalFrames};
            try {
              const anims = typeof document.getAnimations === 'function'
                ? document.getAnimations({ subtree: true })
                : [];
              for (const anim of anims) {
                try {
                  anim.pause();
                  anim.currentTime = tMs;
                } catch {}
              }
            } catch {}
            if (typeof window.__STUDIO_SEEK__ === 'function') {
              await window.__STUDIO_SEEK__(tMs, frame, total);
            }
            await new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
            return true;
          })()`,
          awaitPromise: true,
          returnByValue: true,
        },
        sessionId,
      );

      if (evalResult.exceptionDetails) {
        const desc =
          evalResult.exceptionDetails.exception?.description ||
          evalResult.exceptionDetails.text ||
          'Script evaluation error';
        throw new Error(`HTML animation threw at frame ${frame} (t=${tMs}ms): ${desc}`);
      }

      const shot = await cdp.send(
        'Page.captureScreenshot',
        {
          format: 'png',
          fromSurface: true,
          omitBackground: Boolean(opts.transparent),
        },
        sessionId,
      );
      if (!shot.data) {
        throw new Error(`Empty screenshot payload at frame ${frame}`);
      }
      const framePath = path.join(framesDir, `frame_${String(frame).padStart(5, '0')}.png`);
      fs.writeFileSync(framePath, Buffer.from(shot.data, 'base64'));

      const capturePct = Math.floor(((frame + 1) / opts.totalFrames) * 80);
      const decile = Math.floor(capturePct / 10) * 10;
      if (decile >= 10 && decile > lastReportedDecile) {
        lastReportedDecile = decile;
        emitProgress(decile);
      }
    }

    // Close browser immediately before FFmpeg encoding to free CPU & memory
    await cdp.send('Browser.close').catch(() => {});
    cdp.close();
    cdp = null;
    await terminateBrowser(browserProc);
    browserProc = null;

    emitProgress(90);
    fs.mkdirSync(path.dirname(opts.out), { recursive: true });

    const inputPattern = path.join(framesDir, 'frame_%05d.png');
    const ffmpegArgs = [
      '-hide_banner',
      '-nostdin',
      '-y',
      '-v',
      'error',
      '-framerate',
      String(opts.fps),
      '-i',
      inputPattern,
    ];

    if (opts.format === 'mp4') {
      ffmpegArgs.push(
        '-c:v',
        'libx264',
        '-preset',
        'medium',
        '-crf',
        '18',
        '-pix_fmt',
        'yuv420p',
        '-movflags',
        '+faststart',
        '-an',
        opts.out,
      );
    } else if (opts.transparent) {
      ffmpegArgs.push(
        '-c:v',
        'libvpx-vp9',
        '-pix_fmt',
        'yuva420p',
        '-auto-alt-ref',
        '0',
        '-b:v',
        '0',
        '-crf',
        '24',
        '-deadline',
        'good',
        '-cpu-used',
        '2',
        '-an',
        opts.out,
      );
    } else {
      ffmpegArgs.push(
        '-c:v',
        'libvpx-vp9',
        '-pix_fmt',
        'yuv420p',
        '-b:v',
        '0',
        '-crf',
        '26',
        '-deadline',
        'good',
        '-cpu-used',
        '2',
        '-an',
        opts.out,
      );
    }

    await runFfmpeg(opts.ffmpeg, ffmpegArgs);

    const outStat = fs.existsSync(opts.out) ? fs.statSync(opts.out) : null;
    if (!outStat || !outStat.isFile() || outStat.size === 0) {
      throw new Error(`FFmpeg finished without creating a non-empty output at ${opts.out}`);
    }

    emitProgress(100);
    process.stdout.write(
      `${JSON.stringify({ ok: true, out: opts.out, frames: opts.totalFrames })}\n`,
    );
  } finally {
    if (cdp) {
      try { cdp.close(); } catch {}
    }
    if (browserProc) {
      await terminateBrowser(browserProc).catch(() => {});
    }
    try {
      fs.rmSync(tempRoot, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
    } catch {}
  }
}

main().catch((err) => {
  fail(err?.message || String(err));
});
