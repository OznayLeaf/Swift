/**
 * Candidate evaluation harness for Swift's source ecosystem.
 *
 *   node engine/resolvers/eval.cjs [--json out.json]
 *
 * Runs every candidate adapter against a fixed title set, then *verifies* each
 * returned stream: HLS masters must answer 200 and expose real variants whose
 * media playlists carry segments; progressive files must answer a range request.
 * A candidate only "works" when at least one stream survives that check.
 *
 * Candidates live in the vendored TMDB-Embed-API checkout; Showbox (needs a
 * FebBox JWT) and NetMirror (mirrors a subscription catalogue) are deliberately
 * excluded: they rely on credentials/access controls rather than public embeds.
 */
const path = require('node:path');
const fs = require('node:fs');

const VENDOR = path.join(__dirname, '..', '.vendor', 'tmdb-embed-api', 'providers');

const CANDIDATES = [
    { id: 'videasy', fn: 'getVideasyStreams' },
    { id: 'vidlink', fn: 'getVidlinkStreams' },
    { id: 'vaplayer', fn: 'getVaplayerStreams' },
    { id: 'castletv', fn: 'getCastletvStreams' },
    { id: 'hdghartv', fn: 'getHdghartvStreams' },
    { id: 'onetouchtv', fn: 'getOnetouchtvStreams' },
    { id: 'zxcstreams', fn: 'getZxcstreamsStreams' },
    { id: 'streamflix', fn: 'getStreamflixStreams' },
    { id: 'dahmermovies', fn: 'getDahmermoviesStreams' },
    { id: '4khdhub', fn: 'get4KHDHubStreams' },
    { id: 'vixsrc', fn: 'getVixsrcStreams' },
];

const TITLES = [
    { label: 'Spider-Verse', type: 'movie', id: 1263337 },
    { label: 'Fight Club', type: 'movie', id: 550 },
    { label: 'Dune: Part Two', type: 'movie', id: 693134 },
    { label: 'GoT S1E1', type: 'tv', id: 1399, season: 1, episode: 1 },
    { label: 'HotD S1E1', type: 'tv', id: 94997, season: 1, episode: 1 },
];

const UA = 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/150 Safari/537.36';
const STREAM_TIMEOUT = 45_000;
const VERIFY_TIMEOUT = 25_000;

function withTimeout(promise, ms, label) {
    return Promise.race([
        promise,
        new Promise((_, reject) => setTimeout(() => reject(new Error(`${label} timed out after ${ms}ms`)), ms)),
    ]);
}

/** Highest resolution advertised by an HLS master, or null. */
function parseMaster(text) {
    if (!text.includes('#EXTM3U')) return null;
    const variants = [];
    for (const line of text.split('\n')) {
        if (!line.startsWith('#EXT-X-STREAM-INF')) continue;
        const res = /RESOLUTION=(\d+)x(\d+)/.exec(line);
        variants.push(res ? Number(res[2]) : 0);
    }
    return { isMaster: variants.length > 0, heights: variants };
}

async function fetchText(url, headers, range) {
    const h = { 'User-Agent': UA, ...(headers || {}) };
    if (range) h.Range = range;
    const ctl = new AbortController();
    const timer = setTimeout(() => ctl.abort(), VERIFY_TIMEOUT);
    try {
        const res = await fetch(url, { headers: h, redirect: 'follow', signal: ctl.signal });
        const buf = await res.arrayBuffer();
        return { status: res.status, type: res.headers.get('content-type') || '', text: Buffer.from(buf).toString('utf8') };
    } catch (error) {
        return { status: 0, type: '', text: '', error: String(error?.message || error) };
    } finally {
        clearTimeout(timer);
    }
}

/** True when the stream URL really serves media we could hand to ExoPlayer. */
async function verify(stream) {
    const url = stream.url;
    if (!url || !/^https?:\/\//.test(url)) return { ok: false, why: 'not an http url' };
    const looksHls = /\.m3u8(\?|$)/i.test(url) || stream.type === 'hls';
    const first = await fetchText(url, stream.headers, looksHls ? undefined : 'bytes=0-2048');
    if (first.status !== 200 && first.status !== 206) return { ok: false, why: `HTTP ${first.status || first.error}` };

    const master = parseMaster(first.text);
    if (master && master.isMaster) {
        const variantUrl = first.text
            .split('\n')
            .map((l) => l.trim())
            .find((l) => l && !l.startsWith('#'));
        if (!variantUrl) return { ok: false, why: 'master without variants' };
        const absolute = new URL(variantUrl, url).href;
        const media = await fetchText(absolute, stream.headers);
        if (media.status !== 200 || !media.text.includes('#EXTINF')) {
            return { ok: false, why: `variant ${media.status} without segments` };
        }
        const heights = master.heights.filter(Boolean);
        return { ok: true, kind: 'hls', heights, max: heights.length ? Math.max(...heights) : 0 };
    }
    if (master && !master.isMaster) {
        const media = await fetchText(url, stream.headers);
        if (media.status !== 200 || !media.text.includes('#EXTINF')) {
            return { ok: false, why: 'media playlist without segments' };
        }
        return { ok: true, kind: 'hls', heights: [], max: 0 };
    }
    // Progressive file: a range request that returns data is enough.
    return { ok: true, kind: 'mp4', heights: [], max: Number((stream.quality || '').replace(/\D/g, '')) || 0 };
}

async function runCandidate(candidate, title) {
    let mod;
    try {
        mod = require(path.join(VENDOR, `${candidate.id}.js`));
    } catch (error) {
        return { candidate: candidate.id, title: title.label, streams: 0, verified: {}, error: `load: ${error.message}` };
    }
    const fn = mod[candidate.fn];
    if (typeof fn !== 'function') {
        return { candidate: candidate.id, title: title.label, streams: 0, verified: {}, error: 'export missing' };
    }
    let list;
    try {
        list = await withTimeout(
            Promise.resolve(
                title.type === 'movie'
                    ? fn(title.id, 'movie')
                    : fn(title.id, 'tv', title.season, title.episode),
            ),
            STREAM_TIMEOUT,
            candidate.id,
        );
    } catch (error) {
        return { candidate: candidate.id, title: title.label, streams: 0, verified: {}, error: String(error.message || error) };
    }
    const streams = Array.isArray(list) ? list.filter((s) => s && s.url) : [];
    const verified = { ok: 0, hls: 0, mp4: 0, best: 0, subs: 0, failures: [] };
    for (const stream of streams.slice(0, 4)) {
        const result = await verify(stream);
        if (result.ok) {
            verified.ok += 1;
            verified[result.kind] += 1;
            verified.best = Math.max(verified.best, result.max || 0);
            verified.subs = Math.max(verified.subs, (stream.subtitles || []).length);
        } else if (verified.failures.length < 2) {
            verified.failures.push(result.why);
        }
    }
    return {
        candidate: candidate.id,
        title: title.label,
        streams: streams.length,
        verified,
        sample: streams[0] ? { quality: streams[0].quality, url: String(streams[0].url).slice(0, 90), headers: !!streams[0].headers } : null,
    };
}

async function main() {
    if (!process.env.TMDB_API_KEY) {
        console.error('TMDB_API_KEY is required');
        process.exit(1);
    }
    const results = [];
    for (const candidate of CANDIDATES) {
        for (const title of TITLES) {
            process.stdout.write(`\r${candidate.id.padEnd(14)} ${title.label.padEnd(16)}`);
            const result = await runCandidate(candidate, title);
            results.push(result);
            const v = result.verified || {};
            console.log(
                `\r${candidate.id.padEnd(14)} ${title.label.padEnd(16)} streams=${String(result.streams).padStart(2)} playable=${String(v.ok || 0)} best=${v.best || 0}p subs=${v.subs || 0}${result.error ? `  ERR ${result.error.slice(0, 60)}` : ''}`,
            );
        }
    }

    const totals = new Map();
    for (const r of results) {
        const t = totals.get(r.candidate) || { playable: 0, titles: 0, best: 0, subs: 0 };
        t.playable += r.verified?.ok || 0;
        if ((r.verified?.ok || 0) > 0) t.titles += 1;
        t.best = Math.max(t.best, r.verified?.best || 0);
        t.subs = Math.max(t.subs, r.verified?.subs || 0);
        totals.set(r.candidate, t);
    }
    console.log('\n=== summary ===');
    for (const [id, t] of [...totals].sort((a, b) => b[1].playable - a[1].playable)) {
        console.log(`${id.padEnd(14)} playable=${String(t.playable).padStart(2)} titles=${t.titles}/${TITLES.length} best=${t.best}p subs=${t.subs}`);
    }
    const outIndex = process.argv.indexOf('--json');
    if (outIndex > -1 && process.argv[outIndex + 1]) {
        fs.writeFileSync(process.argv[outIndex + 1], JSON.stringify(results, null, 2));
        console.log(`wrote ${process.argv[outIndex + 1]}`);
    }
}

main().catch((error) => {
    console.error(error);
    process.exit(1);
});
