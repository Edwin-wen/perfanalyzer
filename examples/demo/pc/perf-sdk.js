'use strict';

// 加载通过 node-gyp 编译的 N-API 原生模块（build/Release/profiler_node.node）。
// 跨平台路径：__dirname 在 Windows/macOS/Linux 下均指向本文件所在目录。
const fs = require('fs');
const path = require('path');

function loadNative() {
  const candidates = [];
  if (process.env.PC_DEMO_SDK_NODE) candidates.push(process.env.PC_DEMO_SDK_NODE);
  candidates.push(path.join(__dirname, 'build', 'Release', 'profiler_node.node'));
  candidates.push(path.join(__dirname, 'build', 'Debug', 'profiler_node.node'));
  for (const p of candidates) {
    if (fs.existsSync(p)) return require(p);
  }
  throw new Error(
    '未找到 profiler_sdk Node 原生模块。请在 examples/demo/pc 下执行 `npm install` 与 `npm run build:native`。候选路径: ' +
      candidates.join(', ')
  );
}

const native = loadNative();

module.exports = {
  init: (appName) => native.init(String(appName)),
  shutdown: () => native.shutdown(),
  beginSync: (category, name) => native.beginSync(String(category), String(name)),
  endSync: () => native.endSync(),
  beginAsync: (category, name, cookie) =>
    native.beginAsync(String(category), String(name), Number(cookie) || 0),
  endAsync: (category, name, cookie) =>
    native.endAsync(String(category), String(name), Number(cookie) || 0),
  counter: (category, name, value) =>
    native.counter(String(category), String(name), Math.round(Number(value) || 0)),
};
