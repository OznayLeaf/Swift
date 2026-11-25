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
import externalResolvers from './resolvers/index.cjs';

const TAG = '[engine]';
const log = (...args) => console.log(TAG, ...args);

/// Titles are re-resolved on every tap, but a scrape costs seconds: keep the
/// merged answer briefly so opening a player twice stays instant.
const AGGREGATE_TTL_MS = 10 * 60 * 1000;
const aggregateCache = new Map();
const MOVIE_ROUTE = /^\/v1\/movies\/(\d+)\/?$/;
const EPISODE_ROUTE = /^\/v1\/tv\/(\d+)\/seasons\/(\d+)\/episodes\/(\d+)\/?$/;

const PORT = Number(process.env.SWIFT_ENGINE_PORT);
const TOKEN = process.env.SWIFT_ENGINE_TOKEN;
const TMDB_API_KEY = process.env.TMDB_API_KEY;
// CinePro's own per-provider budget. A provider that has not answered in
// twelve seconds is almost always dead; waiting twenty-five for every one of
// them made the whole CinePro answer miss the gate's deadline, so its sources
// were thrown away and only the external adapters were ever played.
const PROVIDER_TIMEOUT_MS = Number(process.env.SWIFT_PROVIDER_TIMEOUT_MS || 8000);
// The gate waits this long for CinePro before merging without it. It must sit
// above PROVIDER_TIMEOUT_MS so a slow-but-real provider still lands.
const CINEPRO_TIMEOUT_MS = Number(process.env.SWIFT_CINEPRO_TIMEOUT_MS || 9000);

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

/** The internal CinePro answer for one route, or null when it fails. */
function cineproJson(internalPort, route) {
    return new Promise((resolve) => {
        const timer = setTimeout(() => resolve(null), CINEPRO_TIMEOUT_MS);
        const request = http.request(
            { host: '127.0.0.1', port: internalPort, method: 'GET', path: route },
            (response) => {
                let body = '';
                response.setEncoding('utf8');
                response.on('data', (chunk) => (body += chunk));
                response.on('end', () => {
                    clearTimeout(timer);
                    try {
                        resolve(response.statusCode === 200 ? JSON.parse(body) : null);
                    } catch {
                        resolve(null);
                    }
                });
            },
        );
        request.on('error', () => {
            clearTimeout(timer);
            resolve(null);
        });
        request.end();
    });
}

function dedupeSources(sources) {
    const seen = new Map();
    for (const source of sources) {
        const url = typeof source?.url === 'string' ? source.url : '';
        if (!url || seen.has(url)) continue;
        // CinePro's OMSS sources omit `streamable`; without it the app ranked
        // every CinePro source below the external ones and only played a
        // VixSrc 720p stream as a last resort. A source with a URL is
        // streamable by definition here.
        if (typeof source.streamable !== 'boolean') source.streamable = true;
        if (!Array.isArray(source.audio)) source.audio = [];
        seen.set(url, source);
    }
    return [...seen.values()];
}

function dedupeSubtitles(tracks) {
    const seen = new Map();
    for (const track of tracks) {
        const url = typeof track?.url === 'string' ? track.url : '';
        if (!url || seen.has(url)) continue;
        seen.set(url, track);
    }
    return [...seen.values()];
}

/**
 * One title, every backend: CinePro and the external adapters run at the same
 * time, their answers are merged, deduplicated by URL and handed back in the
 * OMSS shape the app already reads. The app then ranks and falls back itself.
 */
/** CinePro's answer, verified, or null when the gate gave up on it. */
function cineproPart(internalPort, route) {
    return (async () => {
        const raw = await cineproJson(internalPort, route);
        if (!raw) return null;
        // CinePro's sources are verified too: a VixSrc master declares its real
        // renditions and its audio languages, and without reading them the app
        // could not tell what a stream carries.
        const sources = dedupeSources(raw.sources ?? []);
        const checked =
            sources.length > 0
                ? await externalResolvers
                      .verifySources(sources)
                      .catch(() => ({ sources, diagnostics: [] }))
                : { sources: [], diagnostics: [] };
        return { raw, sources: checked.sources, diagnostics: checked.diagnostics ?? [] };
    })().catch(() => null);
}

function composeBody(route, cineproAt, cinepro, external) {
    const diagnostics = [
        ...(cinepro?.diagnostics ?? []),
        ...(cinepro?.raw?.diagnostics ?? []),
        ...(external.diagnostics ?? []),
    ];
    // External first: at equal quality the player keeps list order, and these
    // are the sources measured as playable on this network.
    const sources = dedupeSources([...(external.sources ?? []), ...(cinepro?.sources ?? [])]);
    const subtitles = dedupeSubtitles([
        ...(cinepro?.raw?.subtitles ?? []),
        ...(external.subtitles ?? []),
    ]);

    if (sources.length === 0) {
        diagnostics.push({
            code: 'PARTIAL_SCRAPE',
            message: 'no backend returned a playable source',
            field: '',
            severity: 'error',
        });
    }
    log(
        `aggregate ${route}: cinepro=${cinepro?.sources?.length ?? 0} in ${Date.now() - cineproAt}ms ` +
            `external=${external.sources?.length ?? 0} merged=${sources.length}`,
    );

    return JSON.stringify({
        ...(cinepro?.raw ?? {}),
        sources,
        subtitles,
        diagnostics,
        // The show's or film's own language: the player prefers it, then
        // English, instead of letting a dub track win by list order.
        original_language: external.originalLanguage || '',
        backendTimings: external.timings ?? {},
    });
}

function storeAggregate(route, body) {
    // An empty list is usually a transient failure, so it is not cached:
    // pinning it for ten minutes would keep a title on its fallback long after
    // the 1080p sources came back. Successful lists are cached as before.
    if (!body.includes('"sources":[]')) aggregateCache.set(route, { at: Date.now(), body });
    if (aggregateCache.size > 64) {
        const oldest = [...aggregateCache.keys()].slice(0, 16);
        for (const key of oldest) aggregateCache.delete(key);
    }
}

/**
 * One title, every backend. Both halves are always waited for: a source list is
 * only the title's real list when CinePro's providers are in as well, and
 * answering early is what made the same title show a different ladder of
 * qualities every time it was opened. Each half is individually capped (see
 * PROVIDER_TIMEOUT_MS, CINEPRO_TIMEOUT_MS and EXTERNAL_BUDGET_MS), so the wait
 * is bounded, and the one complete list is what gets cached.
 */
/// Requests for one route share one scrape. A detail-screen prefetch and the
/// Watch tap used to race here, starting two full provider fan-outs and
/// waiting for the slower of them; now the tap joins the prefetch already in
/// flight instead of duplicating it.
const aggregateInFlight = new Map();

async function aggregate(internalPort, route, tmdbId, type, season, episode) {
    const cached = aggregateCache.get(route);
    if (cached && Date.now() - cached.at < AGGREGATE_TTL_MS) return cached.body;
    const running = aggregateInFlight.get(route);
    if (running) {
        log(`aggregate ${route}: joined a scrape already in flight`);
        return running;
    }
    const job = scrapeAggregate(internalPort, route, tmdbId, type, season, episode).finally(
        () => aggregateInFlight.delete(route),
    );
    aggregateInFlight.set(route, job);
    return job;
}

async function scrapeAggregate(internalPort, route, tmdbId, type, season, episode) {
    const cineproAt = Date.now();
    const cineproTask = cineproPart(internalPort, route);
    const external = await externalResolvers
        .resolveExternal(tmdbId, type, season, episode)
        .catch((error) => ({
            sources: [],
            subtitles: [],
            diagnostics: [],
            timings: {},
            error: String(error?.message ?? error),
        }));

    // The external backends carry the 1080p files (and the extra audio tracks
    // those files hold). Answering before they were done handed back a
    // 480p/720p list on the first open and the full ladder on the second, so
    // the same title showed different qualities every time it was opened.
    // Wait for the scrape to finish instead: each adapter keeps its own 18 s
    // timeout, and the response is then cached as one complete list.
    const externalFull =
        external.complete === false && external.pending
            ? await external.pending.catch(() => external)
            : external;

    // Wait for CinePro too. It is the half that carries the odd 720p HLS stream
    // and the extra audio tracks, and leaving it out of the first answer meant
    // the next open of the same title showed different sources.
    const cinepro = await cineproTask;

    const body = composeBody(route, cineproAt, cinepro, externalFull);
    storeAggregate(route, body);
    return body;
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

    const gate = http.createServer(async (req, res) => {
        if (req.headers['x-swift-token'] !== TOKEN) {
            res.writeHead(403, { 'content-type': 'text/plain' });
            res.end('swift-engine: missing or invalid token');
            return;
        }
        if (req.method === 'GET') {
            const pathname = (req.url ?? '').split('?')[0];
            const movie = MOVIE_ROUTE.exec(pathname);
            const episode = EPISODE_ROUTE.exec(pathname);
            if (movie || episode) {
                try {
                    const body = movie
                        ? await aggregate(internalPort, pathname, movie[1], 'movie', null, null)
                        : await aggregate(
                              internalPort,
                              pathname,
                              episode[1],
                              'tv',
                              Number(episode[2]),
                              Number(episode[3]),
                          );
                    res.writeHead(200, { 'content-type': 'application/json; charset=utf-8' });
                    res.end(body);
                } catch (error) {
                    log('aggregate failed:', error?.message ?? error);
                    res.writeHead(500, { 'content-type': 'application/json; charset=utf-8' });
                    res.end(JSON.stringify({ error: { code: 'AGGREGATE_FAILED', message: 'source aggregation failed' } }));
                }
                return;
            }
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
