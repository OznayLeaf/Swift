/**
 * Downloads the pinned nodejs-mobile Android runtime (digidem fork, Node 24
 * line) into engine/nodejs-mobile/. Build-time only: Gradle calls this before
 * packaging so libnode.so is available for every packaged ABI.
 */
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const ENGINE_DIR = path.dirname(fileURLToPath(import.meta.url));
const DEST = path.join(ENGINE_DIR, 'nodejs-mobile');
const VERSION = '24.20.0-0';
const URL = `https://github.com/digidem/nodejs-mobile/releases/download/v${VERSION}/nodejs-mobile-android-${VERSION}.zip`;

const marker = path.join(DEST, 'bin', 'x86_64', 'libnode.so');
if (fs.existsSync(marker) && fs.existsSync(path.join(DEST, 'bin', 'arm64-v8a', 'libnode.so'))) {
    console.log(`[nodejs-mobile] ${VERSION} already present`);
    process.exit(0);
}

fs.mkdirSync(DEST, { recursive: true });
const zip = path.join(DEST, `nodejs-mobile-android-${VERSION}.zip`);
console.log(`[nodejs-mobile] downloading ${URL}`);

const response = await fetch(URL, { redirect: 'follow' });
if (!response.ok) throw new Error(`download failed: HTTP ${response.status}`);
fs.writeFileSync(zip, Buffer.from(await response.arrayBuffer()));

if (process.platform === 'win32') {
    execFileSync(
        'powershell.exe',
        ['-NoProfile', '-Command', `Expand-Archive -LiteralPath '${zip}' -DestinationPath '${DEST}' -Force`],
        { stdio: 'inherit' },
    );
} else {
    execFileSync('unzip', ['-q', '-o', zip, '-d', DEST], { stdio: 'inherit' });
}

if (!fs.existsSync(marker)) throw new Error('nodejs-mobile extraction did not produce bin/x86_64/libnode.so');
console.log(`[nodejs-mobile] ready at ${DEST}`);
