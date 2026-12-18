// Local preview: serves public/ and runs api/faucet.js like Vercel does. FAUCET_SEED from env.
import http from 'node:http';
import { readFile } from 'node:fs/promises';
import { extname, join, normalize } from 'node:path';
const root = new URL('../public/', import.meta.url).pathname;
const { default: faucet } = await import('../api/faucet.js');
const types = { '.html': 'text/html', '.js': 'text/javascript', '.wasm': 'application/wasm', '.mp4': 'video/mp4', '.jpg': 'image/jpeg', '.css': 'text/css' };
http.createServer(async (req, res) => {
  if (req.url.startsWith('/api/faucet')) {
    let body = ''; for await (const c of req) body += c;
    req.body = body ? JSON.parse(body) : {};
    res.status = code => { res.statusCode = code; return res; };
    res.json = obj => { res.setHeader('content-type', 'application/json'); res.end(JSON.stringify(obj)); };
    return faucet(req, res);
  }
  const path = normalize(join(root, req.url === '/' ? 'index.html' : req.url.split('?')[0]));
  if (!path.startsWith(root)) { res.statusCode = 403; return res.end(); }
  try { const data = await readFile(path); res.setHeader('content-type', types[extname(path)] || 'application/octet-stream'); res.end(data); }
  catch { res.statusCode = 404; res.end('not found'); }
}).listen(process.env.PORT || 3000, '127.0.0.1', () => console.log(`http://127.0.0.1:${process.env.PORT || 3000}`));
