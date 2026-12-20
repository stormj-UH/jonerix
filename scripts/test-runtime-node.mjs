// Run in a network-isolated builder with a temporary loopback certificate.
import assert from 'node:assert/strict';
import { X509Certificate } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { createServer, get } from 'node:https';
import { once } from 'node:events';
import { rootCertificates } from 'node:tls';
import * as zlib from 'node:zlib';
import { DatabaseSync } from 'node:sqlite';

assert.equal(process.versions.modules, '137');
assert.equal(process.config.variables.distro, 'jonerix');
assert.ok(process.versions.icu);
assert.match(process.versions.zlib, /^1\.4(?:\.|$)/);
const fingerprints = pem => pem.map(cert => new X509Certificate(cert).fingerprint256).sort();
const system = readFileSync('/etc/ssl/cert.pem', 'utf8')
  .match(/-----BEGIN CERTIFICATE-----[\s\S]+?-----END CERTIFICATE-----/g);
assert.equal(rootCertificates.length, 112);
assert.deepEqual(fingerprints(rootCertificates), fingerprints(system));
console.log('PASS Node.js compiled roots match all 112 system roots');

const db = new DatabaseSync(':memory:');
db.exec("CREATE TABLE items (word TEXT); INSERT INTO items VALUES ('jonerix')");
assert.equal(db.prepare('SELECT word FROM items').get().word, 'jonerix');
db.close();

const data = Buffer.from('jonerix '.repeat(16384));
for (const [compress, decompress] of [
  [zlib.gzipSync, zlib.gunzipSync],
  [zlib.brotliCompressSync, zlib.brotliDecompressSync],
  [zlib.zstdCompressSync, zlib.zstdDecompressSync],
]) assert.deepEqual(decompress(compress(data)), data);
console.log('PASS Node.js SQLite, gzip, Brotli and Zstandard');

const cert = readFileSync('/fixtures/localhost.pem');
const key = readFileSync('/fixtures/localhost.key');
const server = createServer({ cert, key }, (req, res) => res.end('ok'));
server.listen(0, '127.0.0.1');
await once(server, 'listening');
const url = 'https://localhost:' + server.address().port + '/';
const request = ca => new Promise((resolve, reject) => {
  const req = get(url, { ca, family: 4, timeout: 10000 }, res => {
    let body = '';
    res.on('data', chunk => { body += chunk; });
    res.on('end', () => resolve(body));
    res.on('error', reject);
  });
  req.on('timeout', () => req.destroy(new Error('timeout')));
  req.on('error', reject);
});
try {
  await assert.rejects(request(), { code: 'DEPTH_ZERO_SELF_SIGNED_CERT' });
  assert.equal(await request(cert), 'ok');
  console.log('PASS Node.js default HTTPS agent rejects untrusted and accepts trusted localhost');
} finally {
  server.close();
}
