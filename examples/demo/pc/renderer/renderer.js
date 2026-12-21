'use strict';

(function () {
  const api = window.pcDemo;
  const statusEl = document.getElementById('status');

  if (!api) {
    if (statusEl) statusEl.textContent = 'preload unavailable';
    return;
  }

  const framesEl = document.getElementById('frames');
  const rssEl = document.getElementById('rss');
  const progressEl = document.getElementById('progress');
  const durationMs = Math.max(1000, Number(api.durationMs) || 5000);
  const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

  // 以有限循环忙等模拟渲染 / 解析等 CPU 工作，便于 CPU 采样看到热点。
  function busyWait(ms) {
    const end = performance.now() + ms;
    let acc = 0;
    while (performance.now() < end) {
      for (let i = 0; i < 2000; i++) acc += Math.sqrt(i);
    }
    return acc;
  }

  async function run() {
    // Renderer 启动 Span：等第一轮事件循环 / 首屏后结束。
    api.beginSync('Launch', 'RendererStart');
    await sleep(0);
    api.ready();
    api.endSync();

    const start = performance.now();
    let frames = 0;
    let asyncStarted = false;
    let sleepDone = false;

    while (performance.now() - start < durationMs) {
      const frameStart = performance.now();

      api.beginSync('Render', 'PresentFrame');
      try {
        busyWait(8);
      } finally {
        api.endSync();
      }

      api.beginSync('Parse', 'ParseDocument');
      try {
        busyWait(2);
      } finally {
        api.endSync();
      }

      const frameNow = performance.now();
      api.counter('GPU', 'FrameGpuTimeUs', Math.max(1, Math.round((frameNow - frameStart) * 1000)));
      api.counter('Memory', 'RssMb', Math.max(1, Math.round(api.rssMb())));
      frames++;

      const elapsed = performance.now() - start;
      if (!asyncStarted && elapsed >= 1500) {
        asyncStarted = true;
        api.beginAsync('Async', 'DecodeImage', 42);
        setTimeout(() => api.endAsync('Async', 'DecodeImage', 42), 100);
      }

      if (!sleepDone && elapsed >= 2500) {
        sleepDone = true;
        api.beginSync('IO', 'SleepBlocked');
        await sleep(120);
        api.endSync();
      }

      if (framesEl) framesEl.textContent = String(frames);
      if (rssEl) rssEl.textContent = `${api.rssMb().toFixed(1)} MB`;
      if (progressEl) progressEl.style.width = `${Math.min(100, ((performance.now() - start) / durationMs) * 100)}%`;

      // 让出事件循环，驱动下一帧（约 18ms 一帧，5 秒约 270+ 帧）。
      await sleep(8);
    }

    const elapsedMs = Math.round(performance.now() - start);
    if (framesEl) framesEl.textContent = String(frames);
    if (statusEl) statusEl.textContent = 'done';
    if (progressEl) progressEl.style.width = '100%';
    api.log(`completed frames=${frames} elapsed=${elapsedMs}ms duration=${durationMs}ms`);
    api.done(frames);
  }

  run().catch((err) => {
    const message = err && err.stack ? err.stack : String(err);
    if (statusEl) statusEl.textContent = 'error';
    api.log(`error: ${message}`);
    // 仍然通知主进程结束，避免一直挂起。
    try {
      api.done(0);
    } catch (_) {
      // ignore
    }
  });
})();
