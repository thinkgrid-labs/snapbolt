// Benchmark corpus: public photos from Wikimedia Commons (the same images the
// Vite demo uses), downloaded on first run and verified by SHA-256. They are not
// committed to the repository.
import fs from 'node:fs';
import path from 'node:path';
import crypto from 'node:crypto';

export const CORPUS = [
  {
    name: 'cat.jpg',
    url: 'https://upload.wikimedia.org/wikipedia/commons/1/15/Cat_August_2010-4.jpg',
    sha256: '2743ac102aca5d2aec6870e1a127041d97d1fd5b0be0900e58ec9e179f33a442',
  },
  {
    name: 'fruits.jpg',
    url: 'https://upload.wikimedia.org/wikipedia/commons/2/2f/Culinary_fruits_front_view.jpg',
    sha256: '6b9963e12cdb70a66223a0142d4d2b7ab32e0be57052cbd4c527020220a76e26',
  },
  {
    name: 'bridge.jpg',
    url: 'https://upload.wikimedia.org/wikipedia/commons/0/0c/GoldenGateBridge-001.jpg',
    sha256: '014f81f7e6430610312e6eb3a3e042ff4e5a6145b5d808b949ceeb3c5025a19a',
  },
  {
    name: 'sunflower.jpg',
    url: 'https://upload.wikimedia.org/wikipedia/commons/4/41/Sunflower_from_Silesia2.jpg',
    sha256: 'c6f91a01bd0688c83088def88e48d94da65731e351370e22ea359f687f13cbf1',
  },
];

export const CACHE_DIR = path.join(path.dirname(new URL(import.meta.url).pathname), '.cache');

async function download(url) {
  // Wikimedia rate-limits bursts (HTTP 429): retry with backoff, honouring Retry-After.
  for (let attempt = 0; ; attempt++) {
    const resp = await fetch(url, { headers: { 'user-agent': 'snapbolt-benchmark (https://github.com/thinkgrid-labs/snapbolt)' } });
    if (resp.ok) return Buffer.from(await resp.arrayBuffer());
    if (resp.status !== 429 && resp.status < 500) throw new Error(`download ${url}: HTTP ${resp.status}`);
    if (attempt >= 5) throw new Error(`download ${url}: HTTP ${resp.status} after ${attempt + 1} attempts`);
    const retryAfter = Number(resp.headers.get('retry-after'));
    const waitMs = Number.isFinite(retryAfter) && retryAfter > 0 ? retryAfter * 1000 : 2000 * 2 ** attempt;
    await new Promise((r) => setTimeout(r, Math.min(waitMs, 60000)));
  }
}

export async function ensureCorpus() {
  fs.mkdirSync(CACHE_DIR, { recursive: true });
  const files = [];
  for (const item of CORPUS) {
    const file = path.join(CACHE_DIR, item.name);
    if (!fs.existsSync(file)) fs.writeFileSync(file, await download(item.url));
    const digest = crypto.createHash('sha256').update(fs.readFileSync(file)).digest('hex');
    if (digest !== item.sha256) throw new Error(`${item.name}: sha256 mismatch (${digest})`);
    files.push(file);
  }
  return files;
}
