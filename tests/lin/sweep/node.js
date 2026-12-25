const http = require('http'), { Worker } = require('worker_threads'), { execSync } = require('child_process');
const s = http.createServer((q, r) => r.end('hi ' + q.url)).listen(0, '127.0.0.1', async () => {
  const t = await (await fetch(`http://127.0.0.1:${s.address().port}/x`)).text();
  const w = await new Promise(d => new Worker('require("worker_threads").parentPort.postMessage(6*7)', { eval: true }).on('message', d));
  console.log('node', process.version, t, w, execSync('echo child').toString().trim()); s.close();
});
