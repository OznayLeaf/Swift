/**
 * Swift engine wrapper — the entry point of the bundle that runs inside the
 * ":engine" Android process on top of nodejs-mobile (architecture.md §8).
 *
 * Responsibilities:
 *  - configure CinePro Core exactly as its own server.ts does, but on loopback
 *    only and with the in-memory cache (no Redis anywhere);
 *  - register the audited provider set explicitly (the bundle cannot rely on
 *    CinePro's runtime directory auto-discovery);
 *  - put a token gate in front of CinePro so no other app on the device can use
 *    the engine;
 *  - keep the process alive through provider failures.
 *
 * CinePro's src/server.ts is not imported because it calls main() on load; the
 * configuration below mirrors it.
 */
import http from 'node:http';
import net from 'node:net';
import { OMSSServer } from '@omss/framework';
import { knownThirdPartyProxies } from './.vendor/core/src/thirdPartyProxies.js';
import { streamPatterns } from './.vendor/core/src/streamPatterns.js';
import { providerClasses } from './.build/providers.generated.js';

const TAG = '[engine]';
const log = (...args) => console.log(TAG, ...args);

const PORT = Number(process.env.SWIFT_ENGINE_PORT);
const TOKEN = process.env.SWIFT_ENGINE_TOKEN;
const TMDB_API_KEY = process.env.TMDB_API_KEY;
const PROVIDER_TIMEOUT_MS = Number(process.env.SWIFT_PROVIDER_TIMEOUT_MS || 25000);

function freePort() {
    return new Promise((resolve, reject) => {
        const probe = net.createServer();
        probe.once('error', reject);
        probe.listen(0, '127.0.0.1', () => {
            const { port } = probe.address();
            probe.close(() => resolve(port));
        });
    });
}

/**
 * A provider must never take the engine down. Each call gets a timeout and the
 * failure is turned into an empty result so the aggregate response still works.
 */
function guardProvider(provider) {
    for (const method of ['getMovieSources', 'getTVSources']) {
        const original = provider[method];
        if (typeof original !== 'function') continue;
        provider[method] = async function guarded(...args) {
            let timer;
            try {
                return await Promise.race([
                    original.apply(provider, args),
                    new Promise((_, reject) => {
                        timer = setTimeout(
                            () => reject(new Error(`provider timeout after ${PROVIDER_TIMEOUT_MS}ms`)),
                            PROVIDER_TIMEOUT_MS,
                        );
                    }),
                ]);
            } catch (error) {
                log(`provider ${provider.id} failed in ${method}:`, error?.message ?? error);
                return { sources: [], subtitles: [], diagnostics: [] };
            } finally {
                clearTimeout(timer);
            }
        };
    }
    return provider;
}

async function start() {
    if (!PORT || !TOKEN) {
        throw new Error('SWIFT_ENGINE_PORT and SWIFT_ENGINE_TOKEN are required');
    }
    if (!TMDB_API_KEY) {
        throw new Error('TMDB_API_KEY is required (a TMDb v3 API key)');
    }

    // The engine announces proxy URLs based on this value, so they point at the
    // token gate rather than the internal port.
    const publicUrl = `http://127.0.0.1:${PORT}`;
    const internalPort = await freePort();

    const server = new OMSSServer({
        name: 'CinePro',
        version: '1.0.0',

        host: '127.0.0.1',
        port: internalPort,
        publicUrl,

        cache: {
            type: 'memory',
            ttl: { sources: 60 * 60, subtitles: 60 * 60 * 24 },
        },

        tmdb: {
            apiKey: TMDB_API_KEY,
            cacheTTL: 24 * 60 * 60,
        },

        proxyConfig: {
            knownThirdPartyProxies,
            streamPatterns,
        },

        cors: {
            origin: publicUrl,
            methods: ['GET', 'OPTIONS'],
            allowedHeaders: ['Content-Type', 'Authorization', 'X-Swift-Token'],
            exposedHeaders: ['Content-Range', 'Accept-Ranges', 'ETag'],
            preflightContinue: false,
            optionsSuccessStatus: 204,
        },

        stremio: { enableNativeAddon: false, stremioAddons: [] },
        mcp: { enabled: false },
    });

    const registry = server.getRegistry();
    const active = [];
    for (const Provider of providerClasses) {
        try {
            // One instance per provider: registering a second one to read its
            // id would run the constructor twice.
            const provider = guardProvider(new Provider());
            registry.register(provider);
            active.push(provider.id ?? Provider.name);
        } catch (error) {
            log(`could not register ${Provider.name}:`, error?.message ?? error);
        }
    }

    log(`providers active: ${active.length} [${active.join(', ')}]`);
    if (active.length < 5) {
        log(`WARNING: only ${active.length} providers active; source quality will suffer`);
    }

    await server.start();
    log(`cinepro listening on 127.0.0.1:${internalPort}`);

    const gate = http.createServer((req, res) => {
        if (req.headers['x-swift-token'] !== TOKEN) {
            res.writeHead(403, { 'content-type': 'text/plain' });
            res.end('swift-engine: missing or invalid token');
            return;
        }
        const upstream = http.request(
            {
                host: '127.0.0.1',
                port: internalPort,
                method: req.method,
                path: req.url,
                headers: { ...req.headers, host: `127.0.0.1:${internalPort}` },
            },
            (response) => {
                res.writeHead(response.statusCode ?? 502, response.headers);
                response.pipe(res);
            },
        );
        upstream.on('error', (error) => {
            log('gate upstream error:', error?.message ?? error);
            if (!res.headersSent) res.writeHead(502, { 'content-type': 'text/plain' });
            res.end('swift-engine: upstream error');
        });
        req.pipe(upstream);
    });

    await new Promise((resolve, reject) => {
        gate.once('error', reject);
        gate.listen(PORT, '127.0.0.1', resolve);
    });

    log(`gate listening on ${publicUrl} (token required)`);
    log('ready');
}

process.on('uncaughtException', (error) => {
    console.error(TAG, 'uncaught exception (engine stays up):', error?.stack ?? error);
});
process.on('unhandledRejection', (error) => {
    console.error(TAG, 'unhandled rejection (engine stays up):', error?.stack ?? error);
});

start().catch((error) => {
    console.error(TAG, 'fatal startup error:', error?.stack ?? error);
    process.exit(1);
});
