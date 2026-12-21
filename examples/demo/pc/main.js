'use strict';

const path = require('path');
const { app, BrowserWindow, ipcMain } = require('electron');
const perf = require('./perf-sdk');

const APP_NAME = 'PcDemo';
const KEEP_OPEN = process.env.PC_DEMO_KEEP_OPEN === '1';
const WATCHDOG_MS = Number(process.env.PC_DEMO_WATCHDOG_MS) || 45000;

// 主进程先初始化 SDK，并在模块加载阶段立即开启启动 Span（在 Electron app ready 之前）。
perf.init(APP_NAME);
perf.beginSync('Launch', 'AppStart');

let win = null;
let startupFinished = false;
let demoFinished = false;
let watchdog = null;

function finishStartup() {
  if (startupFinished) return;
  startupFinished = true;
  // 主线程栈：先结束 Window/CreateWindow，再结束 Launch/AppStart。
  perf.endSync();
  perf.endSync();
  perf.counter('Memory', 'RssMb', Math.round(process.memoryUsage().rss / 1048576));
  console.log('[pc-demo] renderer ready; startup spans ended');
}

function createWindow() {
  perf.beginSync('Window', 'CreateWindow');
  win = new BrowserWindow({
    width: 960,
    height: 640,
    title: 'PerfAnalyzer Electron PC Demo',
    backgroundColor: '#0b1220',
    show: true,
    webPreferences: {
      preload: path.join(__dirname, 'preload.js'),
      contextIsolation: true,
      nodeIntegration: false,
      // preload 需要 require 本地原生模块（profiler_node.node），因此关闭 sandbox。
      sandbox: false,
      backgroundThrottling: false,
    },
  });
  win.loadFile(path.join(__dirname, 'renderer', 'index.html'));
  win.webContents.on('did-finish-load', () => {
    console.log('[pc-demo] renderer did-finish-load');
  });
  win.on('closed', () => {
    win = null;
  });
}

app.whenReady().then(() => {
  console.log(`[pc-demo] app ready (platform=${process.platform}, electron=${process.versions.electron})`);
  createWindow();
  watchdog = setTimeout(() => {
    if (!demoFinished) {
      console.error('[pc-demo] watchdog timeout: renderer did not finish in time');
      perf.shutdown();
      app.exit(3);
    }
  }, WATCHDOG_MS);
});

app.on('window-all-closed', () => {
  app.quit();
});

app.on('before-quit', () => {
  if (watchdog) clearTimeout(watchdog);
  perf.shutdown();
});

ipcMain.on('pc-demo-ready', () => {
  finishStartup();
});

ipcMain.on('pc-demo-log', (_event, message) => {
  console.log(`[renderer] ${message}`);
});

ipcMain.on('pc-demo-done', (_event, frames) => {
  finishStartup();
  if (demoFinished) return;
  demoFinished = true;
  const count = Number(frames) || 0;
  console.log(`[pc-demo] renderer completed ${count} frames`);
  perf.counter('Main', 'FramesDone', count);
  // 等一小会儿让平台后端把最后的事件刷出（ETW / signpost / trace_marker）。
  if (!KEEP_OPEN) {
    setTimeout(() => app.quit(), 300);
  }
});

process.on('uncaughtException', (err) => {
  console.error('[pc-demo] uncaughtException:', err);
  perf.shutdown();
  app.exit(4);
});

process.on('unhandledRejection', (err) => {
  console.error('[pc-demo] unhandledRejection:', err);
  perf.shutdown();
  app.exit(5);
});
