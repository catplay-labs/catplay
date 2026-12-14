'use strict';
// Build deployment files separately; the readable source assets remain unchanged.
const fs = require('node:fs');
const path = require('node:path');
const zlib = require('node:zlib');
const crypto = require('node:crypto');
const files = ['system.html', 'carlife.html', 'diagnostics.html', 'common.css', 'common.js'];
function pack({source, output, esbuild}) {
  source = path.resolve(source);
  if (esbuild.version !== '0.28.1') throw new Error(`Expected esbuild 0.28.1, found ${esbuild.version}; use the documented offline build tool.`);
  output = path.resolve(output);
  if (output === source || output.startsWith(source + path.sep)) throw new Error('Deployment output must be outside the source assets directory.');
  const plain = path.join(output, 'assets'), maps = path.join(output, 'source-maps');
  for (const directory of [plain, maps]) fs.mkdirSync(directory, {recursive: true});
  const manifest = {esbuild: esbuild.version, files: [], source_bytes: 0, minified_bytes: 0, gzip_bytes: 0};
  for (const file of files) {
    const original = fs.readFileSync(path.join(source, file));
    let contents;
    if (file.endsWith('.html')) {
      contents = original; // HTML is already compact; preserve exact text and notices.
    } else {
      const result = esbuild.transformSync(original.toString('utf8'), {
        loader: file.endsWith('.js') ? 'js' : 'css', sourcefile: file,
        minify: true, charset: 'utf8', target: 'es2020', legalComments: 'inline',
        keepNames: file.endsWith('.js'), sourcemap: 'external', sourcesContent: true
      });
      contents = Buffer.from(result.code);
      fs.writeFileSync(path.join(maps, file + '.map'), result.map);
    }
    const compressed = zlib.gzipSync(contents, {level: 9});
    fs.writeFileSync(path.join(plain, file), contents);
    manifest.files.push({file, source_sha256: crypto.createHash('sha256').update(original).digest('hex'), source_bytes: original.length, minified_bytes: contents.length, gzip_bytes: compressed.length, sha256: crypto.createHash('sha256').update(contents).digest('hex')});
    manifest.source_bytes += original.length;
    manifest.minified_bytes += contents.length;
    manifest.gzip_bytes += compressed.length;
  }
  fs.writeFileSync(path.join(output, 'manifest.json'), JSON.stringify(manifest, null, 2) + '\n');
  return manifest;
}
module.exports = {pack};
if (require.main === module) {
  const [moduleDirectory, source, output] = process.argv.slice(2);
  if (!moduleDirectory || !source || !output) throw new Error('Usage: node pack-assets.cjs /absolute/path/to/esbuild /absolute/source/assets /absolute/output/directory');
  console.log(JSON.stringify(pack({esbuild: require(path.resolve(moduleDirectory)), source, output}), null, 2));
}
