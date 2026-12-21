'use strict';

const { contextBridge, ipcRenderer } = require('electron');
const perf = require('./perf-sdk');

// preload 运行在 renderer 进程；每个 Electron 进程有独立的 profiler_sdk 全局状态。
perf.init('PcDemo');

const durationFromEnv = Number(process.env.PC_DEMO_DURATION_MS);
const durationMs = Number.isFinite(durationFromEnv) && durationFromEnv > 0 ? durationFromEnv : 5000;

contextBridge.exposeInMainWorld('pcDemo', {
  durationMs,
  beginSync: (category, name) => perf.beginSync(category, name),
  endSync: () => perf.endSync(),
  beginAsync: (category, name, cookie) => perf.beginAsync(category, name, cookie),
  endAsync: (category, name, cookie) => perf.endAsync(category, name, cookie),
  counter: (category, name, value) => perf.counter(category, name, value),
  // renderer 进程当前 RSS（MB），用于 Memory/RssMb Counter
  rssMb: () => process.memoryUsage().rss / 1048576,
  ready: () => ipcRenderer.send('pc-demo-ready'),
  done: (frames) => {
    perf.shutdown();
    ipcRenderer.send('pc-demo-done', frames);
  },
  log: (message) => ipcRenderer.send('pc-demo-log', String(message)),
});
