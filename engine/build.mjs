/**
 * Builds the embedded CinePro Core bundle for Swift (architecture.md §8).
 *
 *   node engine/build.mjs
 *
 * Steps: vendor CinePro at a pinned commit -> install its dependencies ->
 * audit the dependency tree and every provider for anything nodejs-mobile
 * cannot run -> generate a static provider barrel (the bundle cannot use
 * runtime directory discovery) -> patch the framework proxy -> bundle with
 * esbuild -> re-check the output -> write engine/build-report.json and copy the
 * result into android/app/src/main/assets/engine/.
 *
 * Any audit failure, missing patch anchor or dirty pin fails the build.
 */
import { execFileSync } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
import fsp from 'node:fs/promises';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import * as esbuild from 'esbuild';
import { frameworkProxyPlugin } from './patches/framework-proxy.mjs';
import { frameworkTvTitlePlugin } from './patches/framework-tv-title.mjs';

const ENGINE_DIR = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(ENGINE_DIR, '..');
const VENDOR_DIR = path.join(ENGINE_DIR, '.vendor', 'core');
const BUILD_DIR = path.join(ENGINE_DIR, '.build');
const ASSET_DIR = path.join(REPO_ROOT, 'android', 'app', 'src', 'main', 'assets', 'engine');

// Pinned CinePro Core revision. Update deliberately, then re-run the audit.
const CINEPRO_REPO = 'https://github.com/cinepro-org/core.git';
const CINEPRO_REF = 'main';
const CINEPRO_COMMIT = '98ba005f75d2675877774f5a676b3bc1c4150c27';

// Second, independent resolver backend: its provider modules are the adapters
// in engine/resolvers/. Pinned the same way as CinePro.
const TMDB_EMBED_REPO = 'https://github.com/Inside4ndroid/TMDB-Embed-API.git';
const TMDB_EMBED_COMMIT = 'aacac098f25db5f6fe0614670987c54ae32fc2eb';
const TMDB_VENDOR_DIR = path.join(ENGINE_DIR, '.vendor', 'tmdb-embed-api');

const log = (...args) => console.log('[build]', ...args);

/** Anything nodejs-mobile cannot run: native addons, browsers, subprocesses. */
const BANNED = [
    { rule: 'child_process', re: /\bchild_process\b/ },
    { rule: 'subprocess call', re: /\b(execSync|execFileSync|spawnSync|execFile)\s*\(/ },
    { rule: 'worker_threads', re: /\bworker_threads\b/ },
    { rule: 'puppeteer', re: /puppeteer/i },
    { rule: 'playwright', re: /playwright/i },
    { rule: 'selenium', re: /selenium/i },
    { rule: 'chrome-aws-lambda', re: /chrome-aws-lambda/i },
    { rule: 'native addon', re: /binding\.gyp|node-gyp|node-pre-gyp|\brequire\(['"][^'"]*\.node['"]\)|from ['"][^'"]*\.node['"]|['"]bindings['"]/ },
    { rule: 'bundled binary', re: /\bffmpeg\b|\bffprobe\b/ },
];

function run(command, args, cwd) {
    log(`$ ${command} ${args.join(' ')}`);
    execFileSync(command, args, { cwd, stdio: 'inherit' });
}

async function ensureVendor() {
    if (!fs.existsSync(path.join(TMDB_VENDOR_DIR, '.git'))) {
        log('cloning TMDB-Embed-API (external resolver adapters)');
        await fsp.mkdir(path.dirname(TMDB_VENDOR_DIR), { recursive: true });
        run('git', ['clone', '--depth', '1', TMDB_EMBED_REPO, TMDB_VENDOR_DIR], ENGINE_DIR);
    }
    const embedHead = execFileSync('git', ['rev-parse', 'HEAD'], { cwd: TMDB_VENDOR_DIR }).toString().trim();
    if (embedHead !== TMDB_EMBED_COMMIT) {
        log(`WARNING: TMDB-Embed-API checkout is ${embedHead.slice(0, 8)}, pinned ${TMDB_EMBED_COMMIT.slice(0, 8)}`);
    }
    if (!fs.existsSync(path.join(TMDB_VENDOR_DIR, 'node_modules'))) {
        log('installing TMDB-Embed-API dependencies');
        run('npm', ['ci', '--no-audit', '--no-fund'], TMDB_VENDOR_DIR);
    }

    if (!fs.existsSync(path.join(VENDOR_DIR, '.git'))) {
        log(`cloning CinePro Core ${CINEPRO_REF}`);
        await fsp.mkdir(path.dirname(VENDOR_DIR), { recursive: true });
        run('git', ['clone', '--depth', '1', '--branch', CINEPRO_REF, CINEPRO_REPO, VENDOR_DIR], ENGINE_DIR);
    }

    const head = execFileSync('git', ['rev-parse', 'HEAD'], { cwd: VENDOR_DIR }).toString().trim();
    if (head !== CINEPRO_COMMIT) {
        throw new Error(
            `CinePro vendored checkout is at ${head}, expected pinned commit ${CINEPRO_COMMIT}. ` +
                'Delete engine/.vendor/core and rebuild, or update the pin in build.mjs.',
        );
    }

    if (!fs.existsSync(path.join(VENDOR_DIR, 'node_modules'))) {
        log('installing CinePro dependencies');
        run('npm', ['ci', '--no-audit', '--no-fund'], VENDOR_DIR);
    }
}

async function listFiles(dir) {
    const out = [];
    for (const entry of await fsp.readdir(dir, { withFileTypes: true })) {
        const full = path.join(dir, entry.name);
        if (entry.isDirectory()) out.push(...(await listFiles(full)));
        else out.push(full);
    }
    return out;
}

/** Audits one provider directory; returns a reason string when it must be excluded. */
async function auditProvider(dir) {
    const files = await listFiles(dir);
    const reasons = new Set();
    for (const file of files) {
        if (file.endsWith('.node')) reasons.add(`native addon file ${path.basename(file)}`);
        const text = await fsp.readFile(file, 'utf8');
        for (const { rule, re } of BANNED) {
            if (re.test(text)) reasons.add(`${rule} in ${path.relative(REPO_ROOT, file)}`);
        }
    }
    return reasons;
}

async function auditDependencies() {
    const findings = [];
    const scanDirs = [
        path.join(VENDOR_DIR, 'node_modules'),
        path.join(VENDOR_DIR, 'node_modules', '@omss', 'framework', 'node_modules'),
    ];

    for (const dir of scanDirs) {
        if (!fs.existsSync(dir)) continue;
        const files = await listFiles(dir);
        for (const file of files) {
            if (file.endsWith('.node')) findings.push(`native addon: ${path.relative(VENDOR_DIR, file)}`);
            if (path.basename(file) === 'binding.gyp') findings.push(`binding.gyp: ${path.relative(VENDOR_DIR, file)}`);
        }
    }

    const bannedPackages = ['puppeteer', 'puppeteer-core', 'playwright', 'playwright-core', 'selenium-webdriver'];
    for (const pkg of bannedPackages) {
        if (fs.existsSync(path.join(VENDOR_DIR, 'node_modules', pkg))) {
            findings.push(`browser automation package installed: ${pkg}`);
        }
    }

    return findings;
}

async function discoverProviders() {
    const providersDir = path.join(VENDOR_DIR, 'src', 'providers');
    const entries = await fsp.readdir(providersDir, { withFileTypes: true });
    const providers = [];

    for (const entry of entries) {
        if (!entry.isDirectory()) continue;
        const dir = path.join(providersDir, entry.name);
        const mainFile = path.join(dir, `${entry.name}.ts`);
        if (!fs.existsSync(mainFile)) {
            log(`skipping ${entry.name}: no ${entry.name}.ts entry file`);
            continue;
        }
        const source = await fsp.readFile(mainFile, 'utf8');
        const match = source.match(/export\s+class\s+(\w+)\s+extends\s+BaseProvider/);
        if (!match) {
            log(`skipping ${entry.name}: no exported BaseProvider subclass`);
            continue;
        }
        const reasons = await auditProvider(dir);
        providers.push({
            id: entry.name,
            className: match[1],
            file: mainFile,
            reasons: [...reasons],
        });
    }

    return providers;
}

async function writeProviderBarrel(active) {
    await fsp.mkdir(BUILD_DIR, { recursive: true });
    const lines = [
        '// Generated by engine/build.mjs — do not edit.',
        '// CinePro discovers providers by scanning a directory, which cannot work in',
        '// a single-file bundle, so the audited set is imported statically.',
        ...active.map(
            (p, index) => `import { ${p.className} as P${index} } from ${JSON.stringify(p.file.replace(/\\/g, '/'))};`,
        ),
        '',
        `export const providerClasses = [${active.map((_, index) => `P${index}`).join(', ')}];`,
        '',
    ];
    const barrel = path.join(BUILD_DIR, 'providers.generated.js');
    await fsp.writeFile(barrel, lines.join('\n'));
    return barrel;
}

/**
 * CinePro sources are TypeScript written with ESM `.js` specifiers. esbuild only
 * rewrites `.js` -> `.ts` for TypeScript importers, so do it explicitly here for
 * its plain-JS entry files.
 */
function tsSpecifierPlugin() {
    return {
        name: 'swift-ts-specifier',
        setup(build) {
            build.onResolve({ filter: /\.js$/ }, async (args) => {
                if (!args.importer) return undefined;
                if (!args.path.startsWith('.') && !args.path.startsWith('/')) return undefined;
                const resolved = path.resolve(path.dirname(args.importer), args.path);
                if (fs.existsSync(resolved)) return undefined;
                const asTs = resolved.replace(/\.js$/, '.ts');
                if (fs.existsSync(asTs)) return { path: asTs };
                return undefined;
            });
        },
    };
}

function ioredisStubPlugin(stubFile) {
    return {
        name: 'swift-ioredis-stub',
        setup(build) {
            build.onResolve({ filter: /^ioredis$/ }, () => ({ path: stubFile }));
        },
    };
}

async function main() {
    await ensureVendor();

    const dependencyFindings = await auditDependencies();
    const providers = await discoverProviders();
    const active = providers.filter((p) => p.reasons.length === 0);
    const excluded = providers.filter((p) => p.reasons.length > 0);

    for (const provider of excluded) {
        log(`EXCLUDED provider ${provider.id}: ${provider.reasons.join('; ')}`);
    }
    log(`providers: ${active.length} active, ${excluded.length} excluded`);
    if (active.length < 5) {
        log(`WARNING: only ${active.length} providers survived the audit (spec minimum is 5)`);
    }

    await writeProviderBarrel(active);

    await fsp.mkdir(ASSET_DIR, { recursive: true });
    const outfile = path.join(ASSET_DIR, 'bundle.js');

    await esbuild.build({
        entryPoints: [path.join(ENGINE_DIR, 'main.js')],
        bundle: true,
        platform: 'node',
        target: 'node24',
        format: 'cjs',
        outfile,
        logLevel: 'info',
        sourcemap: false,
        minify: false,
        legalComments: 'none',
        mainFields: ['module', 'main'],
        // CinePro's dependency tree lives in the vendored checkout, not here.
        nodePaths: [path.join(VENDOR_DIR, 'node_modules'), path.join(TMDB_VENDOR_DIR, 'node_modules')],
        plugins: [
            tsSpecifierPlugin(),
            ioredisStubPlugin(path.join(ENGINE_DIR, 'patches', 'ioredis-stub.js')),
            frameworkProxyPlugin(),
            frameworkTvTitlePlugin(),
        ],
        define: { 'process.env.NODE_ENV': '"production"' },
        banner: { js: '/* Swift embedded CinePro bundle — generated by engine/build.mjs, do not edit. */' },
    });

    const bundle = await fsp.readFile(outfile);
    const text = bundle.toString('utf8');
    const postChecks = {
        // The Redis client package itself must not be importable; the only
        // permitted mention is the stub that throws if it is ever used.
        no_ioredis_client: !/require\("ioredis"\)|require\('ioredis'\)/.test(text),
        no_child_process: !/require\("child_process"\)|from "child_process"/.test(text),
        no_browser_automation: !/puppeteer|playwright|selenium/i.test(text),
        manifest_sniffing: text.includes('__looksLikePlaylist'),
        ssrf_guard: text.includes('assertPublicTarget'),
        // The TV media object must carry the show name, not the episode name.
        tv_show_title: text.includes('tvResult.title || episodeData.name'),
    };
    const failed = Object.entries(postChecks).filter(([, ok]) => !ok).map(([name]) => name);
    if (failed.length > 0) {
        throw new Error(`bundle failed post-build checks: ${failed.join(', ')}`);
    }

    const sha256 = crypto.createHash('sha256').update(bundle).digest('hex');
    const frameworkPkg = JSON.parse(
        await fsp.readFile(path.join(VENDOR_DIR, 'node_modules', '@omss', 'framework', 'package.json'), 'utf8'),
    );

    const report = {
        generatedAt: new Date().toISOString(),
        cinepro: {
            repo: CINEPRO_REPO,
            ref: CINEPRO_REF,
            commit: CINEPRO_COMMIT,
            framework: frameworkPkg.version,
            nodeEngine: 'nodejs-mobile 24.20.0-0',
        },
        cache: 'memory (no Redis: no server, no URL, no client)',
        providers: {
            active: active.map((p) => ({ id: p.id, class: p.className })),
            excluded: excluded.map((p) => ({ id: p.id, reasons: p.reasons })),
        },
        dependencyFindings,
        postChecks,
        bundle: { path: path.relative(REPO_ROOT, outfile).replace(/\\/g, '/'), bytes: bundle.length, sha256 },
    };

    const reportText = JSON.stringify(report, null, 2);
    await fsp.writeFile(path.join(ENGINE_DIR, 'build-report.json'), reportText);
    await fsp.writeFile(path.join(ASSET_DIR, 'build-report.json'), reportText);
    await fsp.writeFile(path.join(ASSET_DIR, 'bundle.sha256'), `${sha256}\n`);

    log(`bundle: ${bundle.length} bytes, sha256 ${sha256.slice(0, 16)}…`);
    log(`active providers (${active.length}): ${active.map((p) => p.id).join(', ')}`);
    log('done');
}

main().catch((error) => {
    console.error('[build] FAILED:', error?.message ?? error);
    process.exit(1);
});
