/**
 * External resolver adapters for the Swift engine.
 *
 * CinePro stays the primary backend. This module adds independent adapters over
 * other resolver implementations (vendored TMDB-Embed-API provider modules),
 * queries them concurrently, normalises their streams to the OMSS shape,
 * verifies them and ranks what is left by real quality.
 *
 * Verification is not optional: one adapter "returns" 1080p HLS links whose
 * playlists turn out to be JPEG storyboards (a slideshow of scrubbing
 * thumbnails), and another labels a `Hindi_720` file as 1080p. Both used to be
 * offered as the best source and then fail or play a dub. Every HLS source is
 * therefore checked for a real media playlist, and every quality is read from
 * the URL path and the manifest rather than from the provider's claim.
 *
 * Only providers whose streams were verified as actually playable from the
 * target network are listed here; each was measured before being added (see
 * engine/resolvers/eval.cjs and the report). Providers that depend on account
 * credentials or mirror a subscription catalogue are deliberately excluded.
 */
/**
 * Requires are literal on purpose: the engine is bundled with esbuild, and a
 * computed path cannot be resolved at build time (it would survive as a runtime
 * require of a path that does not exist inside the APK).
 */

/** Each adapter is one independent resolver backend. */
const ADAPTERS = [
    {
        id: 'castletv',
        name: 'CastleTV',
        weight: 9,
        load: () => require('../.vendor/tmdb-embed-api/providers/castletv.js').getCastletvStreams,
    },
    {
        id: '4khdhub',
        name: '4KHDHub',
        weight: 7,
        load: () => require('../.vendor/tmdb-embed-api/providers/4khdhub.js').get4KHDHubStreams,
    },
    {
        id: 'hdghartv',
        name: 'HDGharTV',
        weight: 6,
        load: () => require('../.vendor/tmdb-embed-api/providers/hdghartv.js').getHdghartvStreams,
    },
    {
        id: 'dahmermovies',
        name: 'DahmerMovies',
        weight: 6,
        load: () =>
            require('../.vendor/tmdb-embed-api/providers/dahmermovies.js').getDahmermoviesStreams,
    },
    {
        id: 'vixsrc',
        name: 'VixSrc',
        // HLS master with every rendition and its audio/subtitle renditions:
        // the fastest start of any backend, and its episode URLs are correct
        // for both films and TV.
        weight: 10,
        load: () => require('../.vendor/tmdb-embed-api/providers/vixsrc.js').getVixsrcStreams,
    },
    {
        id: 'vidlink',
        name: 'VidLink',
        weight: 6,
        load: () => require('../.vendor/tmdb-embed-api/providers/vidlink.js').getVidlinkStreams,
    },
    {
        id: 'videasy',
        name: 'Videasy',
        weight: 6,
        load: () => require('../.vendor/tmdb-embed-api/providers/videasy.js').getVideasyStreams,
    },
    {
        id: 'onetouchtv',
        name: 'OneTouchTV',
        weight: 6,
        load: () =>
            require('../.vendor/tmdb-embed-api/providers/onetouchtv.js').getOnetouchtvStreams,
    },
    {
        id: 'streamflix',
        name: 'StreamFlix',
        weight: 5,
        load: () => require('../.vendor/tmdb-embed-api/providers/streamflix.js').getStreamflixStreams,
    },
    {
        id: 'vaplayer',
        name: 'VAPlayer',
        weight: 5,
        load: () => require('../.vendor/tmdb-embed-api/providers/vaplayer.js').getVaplayerStreams,
    },
    {
        id: 'zxcstreams',
        name: 'ZXCStreams',
        weight: 5,
        load: () => require('../.vendor/tmdb-embed-api/providers/zxcstreams.js').getZxcstreamsStreams,
    },
];

// HubCloud extraction walks several redirect hops and, on a busy title, takes
// longer than a fast deadline. The row warms sources in the background, so
// waiting a few more seconds keeps the 1080p streams instead of dropping the
// whole backend.
const ADAPTER_TIMEOUT_MS = 18_000;
const MAX_SOURCES = 16;
/// One backend must not fill the whole list: a title should always keep a
/// quick-starting HLS option next to the big progressive files.
const MAX_PER_ADAPTER = 6;
/// Playlists and file heads are small; a host that never answers must not hold
/// the whole aggregate.
const PROBE_TIMEOUT_MS = 6_500;
/// The answer goes out once the source set has stopped growing: every backend
/// answered, or nothing new arrived for this long after a playable source.
/// Long enough for the probes of a backend that answered a moment ago to land
/// (an HLS source counts only once its playlist answered), so the early answer
/// is a usable list and not a single file.
const SOURCE_SETTLE_MS = 2_500;
/// Hard cap for the first answer. Backends still running past this keep going
/// and their sources land in the engine cache for the next open.
const EXTERNAL_BUDGET_MS = 9_000;
/// TMDb details only pick a preferred audio language; they never hold sources.
const LANGUAGE_WAIT_MS = 1_500;
const UA =
    'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/150 Safari/537.36';

function withTimeout(promise, ms, label) {
    let timer;
    return Promise.race([
        promise.finally(() => clearTimeout(timer)),
        new Promise((_, reject) => {
            timer = setTimeout(() => reject(new Error(`${label} timed out after ${ms}ms`)), ms);
        }),
    ]);
}

/** Wrapper players (`...?u=<base64>`) hide the direct file; unwrap it. */
function unwrapUrl(raw) {
    try {
        const url = new URL(raw);
        const encoded = url.searchParams.get('u');
        if (encoded) {
            const decoded = Buffer.from(encoded.replace(/-/g, '+').replace(/_/g, '/'), 'base64').toString('utf8');
            if (/^https?:\/\//.test(decoded)) return decoded;
        }
    } catch {
        /* not a URL we can parse; keep it as-is */
    }
    return raw;
}

const HEIGHTS = new Set([2160, 1440, 1080, 720, 576, 540, 480, 360, 240]);

/**
 * The resolution the URL itself names. `.../720/index_287.m3u8` and
 * `.../Dune2/Hindi_720/index.m3u8` both mean 720p, and the provider's "1080p"
 * label (it asked for the 1080 rendition) is wrong for both. Structural truth
 * from the path always wins over the claim.
 */
function qualityFromUrl(url) {
    let path;
    try {
        path = decodeURIComponent(new URL(url).pathname);
    } catch {
        return null;
    }
    const found = [];
    for (const match of path.matchAll(/(?:^|[^0-9])(2160|1440|1080|720|576|540|480|360|240)(?:p)?(?:[^0-9]|$)/gi)) {
        const height = Number(match[1]);
        if (HEIGHTS.has(height)) found.push(height);
    }
    if (found.length === 0) return null;
    return Math.max(...found);
}

const DUB_WORDS = {
    hindi: 'hi',
    hin: 'hi',
    tamil: 'ta',
    tam: 'ta',
    telugu: 'te',
    tel: 'te',
    kannada: 'kn',
    kan: 'kn',
    malayalam: 'ml',
    mal: 'ml',
    bengali: 'bn',
    bangla: 'bn',
    marathi: 'mr',
    punjabi: 'pa',
    gujarati: 'gu',
    english: 'en',
    eng: 'en',
    japanese: 'ja',
    jpn: 'ja',
    korean: 'ko',
    kor: 'ko',
    spanish: 'es',
    spa: 'es',
    french: 'fr',
    fre: 'fr',
    german: 'de',
    ger: 'de',
    ita: 'it',
    italian: 'it',
    rus: 'ru',
    russian: 'ru',
    ara: 'ar',
    arabic: 'ar',
    por: 'pt',
    portuguese: 'pt',
};

/**
 * A dub named by the provider or by the file path (`CastleTV [Hindi]`,
 * `.../Dune2/Hindi_720/...`). This is the only per-source audio information
 * some backends give: their "language" is a separate file, not a track inside
 * one file, so the player cannot discover it from the container.
 */
function audioHint(rawUrl, labels) {
    const codes = new Set();
    const text = [labels.join(' ')].filter(Boolean).join(' ');
    for (const match of text.matchAll(/[^a-z0-9]([a-z]{2,10})[^a-z0-9]/gi)) {
        const code = DUB_WORDS[match[1].toLowerCase()];
        if (code) codes.add(code);
    }
    try {
        const path = decodeURIComponent(new URL(rawUrl).pathname);
        for (const part of path.split(/[/_.\-\s]+/)) {
            const code = DUB_WORDS[part.toLowerCase()];
            if (code) codes.add(code);
        }
    } catch {
        /* not a URL we can parse */
    }
    return [...codes];
}

function sourceType(url) {
    return /\.m3u8(\?|$)/i.test(url) ? 'hls' : 'mp4';
}

/**
 * Identity of a source file, ignoring the per-request signature. One CastleTV
 * file is handed out once per language track with a different `Signature` and
 * `Expires`, so comparing whole URLs kept four copies of the same episode and
 * filled every source slot with duplicates.
 */
function dedupeKey(url) {
    try {
        const parsed = new URL(url);
        // CinePro hands back its own proxy; the real file is inside `data`.
        if (/^\/(v1\/)?proxy/.test(parsed.pathname)) {
            const payload = parsed.searchParams.get('data');
            const inner = payload ? JSON.parse(payload)?.url : null;
            if (typeof inner === 'string') return dedupeKey(inner);
        }
        return `${parsed.host}${parsed.pathname}`;
    } catch {
        return url;
    }
}

/**
 * Rank value used by the merge: bigger is better. Resolution first — the
 * picture is what the viewer is picking a source for — then a source that was
 * proven playable, then HLS at the same height because it starts sooner.
 */
function score(source) {
    const height = Number((source.quality || '').replace(/\D/g, '')) || 0;
    const hls = source.type === 'hls' ? 1 : 0;
    const verified = source.verified ? 1 : 0;
    return height * 1000 + verified * 100 + hls * 50 + source.reliability;
}

function normalise(adapter, streams) {
    const out = [];
    for (const stream of streams) {
        if (!stream || typeof stream.url !== 'string') continue;
        const url = new URL(unwrapUrl(stream.url));
        if (!/^https?:/.test(url.protocol)) continue;
        const claimed = String(stream.quality || '').match(/(2160|1440|1080|720|576|540|480|360|240)/)?.[1];
        const structural = qualityFromUrl(url.href);
        const height = structural ?? (claimed ? Number(claimed) : 0);
        const quality = height ? `${height}p` : 'Auto';
        const progressive = sourceType(url.href) !== 'hls';
        // 4K progressive files are 15-40 GB remuxes: not a stream a phone can
        // start, and the player would stall before falling back. HLS at 2160p
        // is still welcome.
        if (progressive && height >= 2160) continue;
        out.push({
            // `new URL` also percent-encodes what providers leave raw: several
            // 4KHDHub files carry spaces and brackets in their filename, and an
            // unescaped path is rejected by the HTTP layer before it ever plays.
            url: url.href,
            type: sourceType(url.href),
            quality,
            streamable: true,
            provider: { id: adapter.id, name: adapter.name },
            reliability: adapter.weight,
            audio: audioHint(url.href, [stream.name, stream.title, stream.provider]),
            label: String(stream.name || stream.title || '').split('\n')[0].slice(0, 120),
            codec: '',
            audio_codecs: [],
            // Several backends hand out a direct file that its CDN only serves
            // with the provider's own Referer. Without keeping it the probe
            // got a 403 and the 1080p source was thrown away as dead, and the
            // player could not have played it either.
            headers:
                stream.headers && typeof stream.headers === 'object'
                    ? Object.fromEntries(
                          Object.entries(stream.headers).filter(
                              ([, value]) => typeof value === 'string' && value.length > 0,
                          ),
                      )
                    : {},
            verified: false,
            subtitles: Array.isArray(stream.subtitles) ? stream.subtitles : [],
        });
    }
    return out;
}

/** The engine's own token, so a loopback proxy source can be probed like any other. */
const ENGINE_TOKEN = process.env.SWIFT_ENGINE_TOKEN || '';

function probeHeaders(url, range = 'bytes=0-262143', extra = {}) {
    const headers = { ...extra, 'User-Agent': UA, Range: range };
    if (/^https?:\/\/(127\.0\.0\.1|localhost)(:\d+)?\//.test(url) && ENGINE_TOKEN) {
        headers['X-Swift-Token'] = ENGINE_TOKEN;
    }
    return headers;
}

/**
 * Read at most `limit` bytes of a URL, never the whole body: a host that
 * ignores the Range header would otherwise stream a multi-gigabyte file here and
 * hold the request open.
 */
async function readHead(url, limit, ms = PROBE_TIMEOUT_MS, extra = {}) {
    return readRange(url, 'bytes=0-262143', limit, ms, extra);
}

/** The same bounded read, for the end of a file (`bytes=-N`). */
async function readRange(url, range, limit, ms = PROBE_TIMEOUT_MS, extra = {}) {
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), ms);
    try {
        const response = await fetch(url, {
            headers: probeHeaders(url, range, extra),
            redirect: 'follow',
            signal: controller.signal,
        });
        let head = Buffer.alloc(0);
        if (response.body) {
            const reader = response.body.getReader();
            try {
                while (head.length < limit) {
                    const { value, done } = await reader.read();
                    if (done) break;
                    head = Buffer.concat([head, Buffer.from(value).subarray(0, limit - head.length)]);
                }
            } finally {
                await reader.cancel().catch(() => {});
            }
        }
        return { response, head };
    } finally {
        clearTimeout(timer);
    }
}

/** The video codec a CODECS attribute or a Matroska track entry names. */
function codecOf(text) {
    if (/avc1|V_MPEG4\/ISO\/AVC/i.test(text)) return 'avc';
    if (/hvc1|hev1|V_MPEGH\/ISO\/HEVC/i.test(text)) return 'hevc';
    if (/av01|V_AV1/i.test(text)) return 'av1';
    return '';
}

/** Audio codec names a CODECS attribute or a container track ID can name. */
const AUDIO_CODEC_IDS = [
    ['mp4a', 'aac'],
    ['ac-3', 'ac3'],
    ['ec-3', 'eac3'],
    ['dtsc', 'dts'],
    ['dtsh', 'dts'],
    ['opus', 'opus'],
    ['flac', 'flac'],
];

function audioCodecOf(text) {
    const lower = text.toLowerCase();
    for (const [needle, name] of AUDIO_CODEC_IDS) {
        if (lower.includes(needle)) return name;
    }
    return '';
}

/** Matroska audio CodecIDs (`A_AAC`, `A_AC3`, `A_EAC3`, …) in a file head. */
function mkvAudioCodecs(buf) {
    const text = buf.toString('latin1');
    const out = new Set();
    const known = [
        ['A_AAC', 'aac'],
        ['A_AC3', 'ac3'],
        ['A_EAC3', 'eac3'],
        ['A_DTS', 'dts'],
        ['A_TRUEHD', 'truehd'],
        ['A_FLAC', 'flac'],
        ['A_OPUS', 'opus'],
        ['A_VORBIS', 'vorbis'],
        ['A_MPEG/L3', 'mp3'],
    ];
    for (const [id, name] of known) {
        if (text.includes(id)) out.add(name);
    }
    return [...out];
}

/** MP4 sample entries (`mp4a`, `ac-3`, `ec-3`) in a file head. */
function mp4AudioCodecs(buf) {
    const text = buf.toString('latin1');
    const out = new Set();
    if (text.includes('mp4a')) out.add('aac');
    if (text.includes('ac-3')) out.add('ac3');
    if (text.includes('ec-3')) out.add('eac3');
    if (text.includes('Opus')) out.add('opus');
    if (text.includes('fLaC')) out.add('flac');
    return [...out];
}

/** Heights, audio languages and codecs a playlist itself declares. */
function parsePlaylist(text) {
    const heights = new Set();
    const audio = new Set();
    const codecs = new Set();
    const audioCodecs = new Set();
    const segments = [];
    for (const raw of text.split('\n')) {
        const line = raw.trim();
        if (!line) continue;
        if (line.startsWith('#EXT-X-STREAM-INF')) {
            const match = /RESOLUTION=\d+x(\d+)/i.exec(line);
            if (match) heights.add(Number(match[1]));
            const language = /(?:^|,)LANGUAGE="([^"]+)"/i.exec(line)?.[1];
            if (language) audio.add(language);
            const codecsAttr = /CODECS="([^"]+)"/i.exec(line)?.[1];
            if (codecsAttr) {
                const codec = codecOf(codecsAttr);
                if (codec) codecs.add(codec);
                const sound = audioCodecOf(codecsAttr);
                if (sound) audioCodecs.add(sound);
            }
            continue;
        }
        if (line.startsWith('#EXT-X-MEDIA')) {
            if (/TYPE=AUDIO/i.test(line)) {
                const language = /LANGUAGE="([^"]+)"/i.exec(line)?.[1];
                const name = /NAME="([^"]+)"/i.exec(line)?.[1];
                if (language) audio.add(language);
                else if (name && DUB_WORDS[name.toLowerCase()]) audio.add(DUB_WORDS[name.toLowerCase()]);
            }
            continue;
        }
        if (line.startsWith('#')) continue;
        segments.push(line);
    }
    const isImage = (segment) => /\.(jpe?g|png|webp|gif|avif)(\?|$)/i.test(segment);
    const imageOnly = segments.length > 0 && segments.every(isImage);
    const imageHead = segments.length >= 3 && segments.slice(0, 3).every(isImage);
    return {
        isPlaylist: text.includes('#EXTM3U'),
        isMaster: /#EXT-X-STREAM-INF/i.test(text),
        heights: [...heights],
        audio: [...audio],
        audioCodecs: [...audioCodecs],
        // AVC is preferred when the ladder offers it; otherwise the only codec
        // found is the one every rendition uses.
        codec: codecs.has('avc') ? 'avc' : [...codecs][0] ?? '',
        segments: segments.length,
        imageOnly,
        imageHead,
    };
}

/**
 * An HLS source is only a source when its playlist is a playlist of video
 * segments. CastleTV answers every archive URL with a JPEG storyboard
 * (`.../720/index_287.m3u8` whose entries are `0.jpg`, `1.jpg`, …): ExoPlayer
 * cannot decode it, but it used to rank above real 1080p files because the
 * provider claimed 1080p.
 */
async function probeHls(source) {
    try {
        const { response, head } = await readHead(source.url, 262_144, undefined, source.headers);
        if (response.status >= 400) {
            // 403/404 from a signed URL is definitive for that URL.
            return { dead: response.status === 404, verified: false };
        }
        const text = head.toString('utf8');
        const playlist = parsePlaylist(text);
        if (!playlist.isPlaylist) return { dead: true, verified: false };
        if (playlist.imageOnly) return { dead: true, verified: false, reason: 'image playlist' };
        if (playlist.segments === 0 && !playlist.isMaster) return { dead: true, verified: false };
        // A storyboard can be cut off before the segment list ends, so the
        // first few entries are checked too: every real stream starts with
        // video segments, never with stills.
        if (playlist.imageHead) return { dead: true, verified: false, reason: 'image playlist' };
        const height = playlist.heights.length ? Math.max(...playlist.heights) : 0;
        return {
            dead: false,
            verified: true,
            heights: playlist.heights,
            audio: playlist.audio,
            audioCodecs: playlist.audioCodecs,
            codec: playlist.codec,
            // A master's RESOLUTION is the truth; a media playlist has none.
            quality: height ? `${height}p` : null,
        };
    } catch {
        // Unknown: keep it, the player falls back if it really does not start.
        return { dead: false, verified: false };
    }
}

/** Language codes inside a Matroska `Language` element (0x22B59C). */
function mkvAudioLanguages(buf) {
    const codes = new Set();
    for (let i = 0; i + 6 < buf.length; i++) {
        if (buf[i] !== 0x22 || buf[i + 1] !== 0xb5 || buf[i + 2] !== 0x9c) continue;
        const size = buf[i + 3];
        if (size < 2 || size > 12 || size >= 0x80) continue;
        const value = buf
            .subarray(i + 4, i + 4 + size)
            .toString('latin1')
            .replace(/\0/g, '')
            .trim()
            .toLowerCase();
        if (/^[a-z]{2,3}$/.test(value) && value !== 'und') codes.add(value);
    }
    return [...codes];
}

/** Language codes from MP4 `mdhd` boxes that belong to a `soun` handler. */
function mp4AudioLanguages(buf) {
    const codes = new Set();
    const decode = (packed) => {
        if (!packed) return null;
        const a = ((packed >> 10) & 0x1f) + 0x60;
        const b = ((packed >> 5) & 0x1f) + 0x60;
        const c = (packed & 0x1f) + 0x60;
        if (a < 0x61 || b < 0x61 || c < 0x61) return null;
        const code = String.fromCharCode(a, b, c).toLowerCase();
        return code === 'und' || code === '\0\0\0' ? null : code;
    };
    for (let i = 4; i + 24 < buf.length; i++) {
        if (buf.toString('latin1', i, i + 4) !== 'mdhd') continue;
        const version = buf[i + 4];
        const at = i + (version === 1 ? 28 : 20);
        if (at + 2 > buf.length) continue;
        // Only count it when an audio handler sits in the same track box.
        const window = buf.toString('latin1', Math.max(0, i - 4096), Math.min(buf.length, i + 256));
        if (!window.includes('soun')) continue;
        const code = decode(buf.readUInt16BE(at));
        if (code) codes.add(code);
    }
    return [...codes];
}

const MEDIA_MAGIC = [
    Buffer.from([0x1a, 0x45, 0xdf, 0xa3]), // EBML (mkv/webm)
    Buffer.from('RIFF', 'latin1'), // avi
    Buffer.from('OggS', 'latin1'),
    Buffer.from('ftyp', 'latin1'), // mp4, at offset 4
];

function looksLikeMedia(head) {
    if (head.length === 0) return true;
    if (MEDIA_MAGIC[0].equals(head.subarray(0, 4))) return true;
    if (MEDIA_MAGIC[1].equals(head.subarray(0, 4))) return true;
    if (MEDIA_MAGIC[2].equals(head.subarray(0, 4))) return true;
    if (head.subarray(4, 8).toString('latin1') === 'ftyp') return true;
    // No recognised container magic: a page (`<`, `{`) is not a video file.
    return head[0] !== 0x7b && head[0] !== 0x3c;
}

/**
 * Size, playability and audio languages of a progressive file from one bounded
 * range request. A 4xx/5xx or an HTML/JSON body proves the link dead; the head
 * bytes carry the container's track languages when the container is Matroska.
 */
async function probeProgressive(source) {
    try {
        // Google's download links answer 200 to a ranged request and then send
        // the whole 6-29 GB file, so seeking into them stalls for the whole
        // fifteen-second guard. They are known-dead as streams; checking costs
        // a timeout that made the source look merely "unknown" and rank as a
        // 1080p option that could never play.
        if (/^video-downloads\.googleusercontent\.com$/i.test(new URL(source.url).host)) {
            return { dead: true, verified: false, reason: 'host ignores range requests' };
        }
        const { response, head } = await readHead(source.url, 262_144, undefined, source.headers);
        if (response.status >= 400) return { dead: true, verified: false };
        const type = (response.headers.get('content-type') || '').toLowerCase();
        if (type.startsWith('text/') || type.includes('json') || type.includes('html')) {
            return { dead: true, verified: false };
        }
        // An HLS master served from a path that does not end in `.m3u8`
        // (workers.dev links do this) is a playlist, not a file.
        if (head.subarray(0, 7).toString('latin1') === '#EXTM3U') {
            const playlist = parsePlaylist(head.toString('utf8'));
            if (playlist.imageOnly || playlist.imageHead) return { dead: true, verified: false, reason: 'image playlist' };
            if (!playlist.isMaster && playlist.segments === 0) return { dead: true, verified: false };
            const height = playlist.heights.length ? Math.max(...playlist.heights) : 0;
            return {
                dead: false,
                verified: true,
                type: 'hls',
                heights: playlist.heights,
                audio: playlist.audio,
                audioCodecs: playlist.audioCodecs,
                codec: playlist.codec,
                quality: height ? `${height}p` : null,
            };
        }
        if (!looksLikeMedia(head)) return { dead: true, verified: false };
        const range = response.headers.get('content-range') || '';
        const total = Number(/\/(\d+)$/.exec(range)?.[1]);
        const reported = Number(response.headers.get('content-length')) || 0;
        const bytes = Number.isFinite(total) && total > 0 ? total : reported;
        // A 200 to a ranged request means the host ignored the Range header and
        // is sending the whole file. Seeking (which MKV and MP4 index loading
        // always does, even at position 0) then cannot work: ExoPlayer asks for
        // a range near the end, waits, and stalls. Google's links behave
        // exactly like this.
        const ignoresRange = response.status === 200 && reported > 0;
        const isMkv = head.subarray(0, 4).equals(MEDIA_MAGIC[0]);
        const isMp4 = head.subarray(4, 8).toString('latin1') === 'ftyp';
        let audio = isMkv ? mkvAudioLanguages(head) : isMp4 ? mp4AudioLanguages(head) : [];
        let audioCodecs = isMkv ? mkvAudioCodecs(head) : isMp4 ? mp4AudioCodecs(head) : [];
        // An MP4 usually keeps its `moov` box at the end, so the head has no
        // track metadata at all. Reading the tail gives the real audio codec
        // and language instead of "unknown" for every such file.
        if (isMp4 && audioCodecs.length === 0) {
            try {
                const { head: tail } = await readRange(
                    source.url,
                    'bytes=-262144',
                    262_144,
                    undefined,
                    source.headers,
                );
                const tailAudio = mp4AudioLanguages(tail);
                const tailCodecs = mp4AudioCodecs(tail);
                if (tailAudio.length > 0) audio = [...new Set([...audio, ...tailAudio])];
                if (tailCodecs.length > 0) audioCodecs = tailCodecs;
            } catch {
                /* the tail is a bonus, not a requirement */
            }
        }
        return {
            dead: false,
            verified: true,
            bytes,
            audio,
            audioCodecs,
            codec: codecOf(head.toString('latin1')),
            unseekable: ignoresRange && reported > 262_144,
        };
    } catch {
        // Unknown: keep the source; the player falls back if it stalls.
        return { dead: false, verified: false };
    }
}

const MAX_PROGRESSIVE_BYTES = 6 * 1024 * 1024 * 1024;

/** The title's original language, from TMDb: what the player should prefer. */
async function originalLanguage(type, tmdbId) {
    try {
        const { getDetails } = require('../.vendor/tmdb-embed-api/utils/tmdb');
        const details = await withTimeout(getDetails(type, tmdbId), 8_000, 'tmdb details');
        return typeof details?.original_language === 'string' ? details.original_language : '';
    } catch {
        return '';
    }
}

/**
 * Queries every adapter for one title. Never throws: a dead adapter becomes a
 * diagnostic, exactly like CinePro's own providers.
 *
 * The answer goes out as soon as the source set stops growing, not when the
 * slowest backend finally times out: one 18 s adapter used to hold a dozen
 * already-probed sources behind a spinner. In that case `pending` is the
 * complete scrape, which the gate uses to warm its cache for the next open.
 */
async function resolveExternal(tmdbId, type, season, episode) {
    const started = Date.now();
    const diagnostics = [];
    const timings = {};
    const collected = [];
    const verdicts = new Map();
    let firstSourceAt = 0;
    let lastSourceAt = 0;

    const probe = async (source) => {
        try {
            const verdict =
                source.type === 'hls' ? await probeHls(source) : await probeProgressive(source);
            verdicts.set(source.url, verdict);
            if (verdict.dead) {
                diagnostics.push({
                    code: 'PROVIDER_ERROR',
                    message: `${source.provider.name}: ${source.quality} ${source.type} is not playable (${verdict.reason ?? 'no media'})`,
                    field: '',
                    severity: 'warning',
                });
            } else {
                const now = Date.now();
                if (!firstSourceAt) firstSourceAt = now;
                lastSourceAt = now;
            }
        } catch {
            verdicts.set(source.url, { dead: false, verified: false });
        }
    };

    const wantOriginal = originalLanguage(type, tmdbId);

    /** The answer from what has been collected so far; safe to call twice. */
    const build = async () => {
        const notes = [...diagnostics];
        // The same file signed once per adapter or per language is one source,
        // not several.
        const unique = new Map();
        for (const source of collected) {
            const key = dedupeKey(source.url);
            const existing = unique.get(key);
            if (!existing) {
                unique.set(key, source);
            } else {
                for (const code of source.audio) if (!existing.audio.includes(code)) existing.audio.push(code);
                if (!existing.label && source.label) existing.label = source.label;
                if (score(source) > score(existing)) unique.set(key, source);
            }
        }

        const candidates = [...unique.values()].sort((a, b) => score(b) - score(a));

        const ranked = [];
        for (const source of candidates) {
            const verdict = verdicts.get(source.url);
            if (verdict?.dead) continue;
            // A resume seek into a 29 GB remux asks the host for a range near the
            // end of the file; Google's links ignore Range and answer 200, so the
            // player waited twelve seconds and fell back. Such a file is not a
            // streamable source, and the size is known from the probe's headers.
            if (verdict?.verified && verdict.unseekable) {
                notes.push({
                    code: 'PROVIDER_ERROR',
                    message: `${source.provider.name}: ${source.quality} file ignores range requests, so it cannot seek`,
                    field: '',
                    severity: 'warning',
                });
                continue;
            }
            if (verdict?.verified && verdict.bytes > MAX_PROGRESSIVE_BYTES) {
                notes.push({
                    code: 'PROVIDER_ERROR',
                    message: `${source.provider.name}: ${source.quality} file is ${Math.round(verdict.bytes / 1024 ** 3)} GB (over the ${MAX_PROGRESSIVE_BYTES / 1024 ** 3} GB limit)`,
                    field: '',
                    severity: 'warning',
                });
                continue;
            }
            // A signed the CDN refuses to us (CinePro's proxy adds its own headers)
            // is not proof of death, but an external HLS link nobody could open is
            // not a source either: CastleTV's storyboards fail exactly here.
            const loopback = /^https?:\/\/(127\.0\.0\.1|localhost)(:\d+)?\//.test(source.url);
            if (source.type === 'hls' && !verdict?.verified && !loopback) continue;
            if (verdict?.verified) {
                if (verdict.type === 'hls') source.type = 'hls';
                source.verified = true;
                // The manifest's own renditions replace the provider's claim.
                if (verdict.quality) {
                    source.quality = verdict.quality;
                    if (source.type === 'hls' && verdict.heights?.length) {
                        source.heights = [...verdict.heights].sort((a, b) => b - a);
                    }
                }
                for (const code of verdict.audio ?? []) {
                    if (!source.audio.includes(code)) source.audio.push(code);
                }
                if (verdict.audioCodecs?.length) source.audio_codecs = verdict.audioCodecs;
                if (verdict.codec) source.codec = verdict.codec;
            }
            source.quality = /^\d+p$/.test(source.quality) ? source.quality : 'Auto';
            ranked.push(source);
        }
        ranked.sort((a, b) => score(b) - score(a));

        const perAdapter = new Map();
        const sources = [];
        for (const source of ranked) {
            if (sources.length >= MAX_SOURCES) break;
            const used = perAdapter.get(source.provider.id) ?? 0;
            if (used >= MAX_PER_ADAPTER) continue;
            perAdapter.set(source.provider.id, used + 1);
            sources.push(source);
        }

        const subtitles = [];
        const seenSubs = new Set();
        for (const source of sources) {
            for (const sub of source.subtitles ?? []) {
                const url = typeof sub?.url === 'string' ? sub.url : '';
                if (!url || seenSubs.has(url)) continue;
                seenSubs.add(url);
                subtitles.push({
                    url,
                    label: sub.lang || sub.language || '',
                    format: /\.vtt(\?|$)/i.test(url) ? 'vtt' : 'srt',
                });
            }
        }

        // `subtitles` and `reliability` are engine bookkeeping, not part of the
        // OMSS shape the app reads; copy instead of deleting them, so a second
        // build still sees the same source list.
        const out = sources.map(({ subtitles: _subtitles, reliability: _reliability, ...rest }) => rest);

        // TMDb details only decide which audio language is preferred; a slow
        // answer must not hold back sources that are ready to play.
        const original = await Promise.race([
            wantOriginal,
            new Promise((resolve) => setTimeout(() => resolve(''), LANGUAGE_WAIT_MS)),
        ]);

        return {
            sources: out,
            subtitles,
            diagnostics: notes,
            timings,
            originalLanguage: original,
            ms: Date.now() - started,
        };
    };

    const work = (async () => {
        await Promise.all(
            ADAPTERS.map(async (adapter) => {
                const at = Date.now();
                try {
                    const fn = adapter.load();
                    const list = await withTimeout(
                        Promise.resolve(type === 'movie' ? fn(tmdbId, 'movie') : fn(tmdbId, 'tv', season, episode)),
                        ADAPTER_TIMEOUT_MS,
                        adapter.id,
                    );
                    const sources = normalise(adapter, Array.isArray(list) ? list : []);
                    collected.push(...sources);
                    // Probing starts as soon as this backend answers, so one slow
                    // backend's network time overlaps another one's probes instead
                    // of every probe waiting for every backend.
                    await Promise.all(sources.slice(0, MAX_PER_ADAPTER + 1).map(probe));
                    timings[adapter.id] = { ms: Date.now() - at, sources: sources.length };
                    if (sources.length === 0) {
                        diagnostics.push({
                            code: 'PROVIDER_ERROR',
                            message: `${adapter.name}: no sources returned`,
                            field: '',
                            severity: 'warning',
                        });
                    }
                } catch (error) {
                    timings[adapter.id] = { ms: Date.now() - at, sources: 0 };
                    diagnostics.push({
                        code: 'PROVIDER_ERROR',
                        message: `${adapter.name}: ${error?.message ?? error}`,
                        field: '',
                        severity: 'error',
                    });
                }
            }),
        );
        return build();
    })();

    // Wait until the list stops growing: every backend answered, or nothing new
    // arrived for a moment, or the hard budget ran out.
    let finished = false;
    const full = work.finally(() => {
        finished = true;
    });
    while (!finished) {
        if (Date.now() - started >= EXTERNAL_BUDGET_MS) break;
        if (firstSourceAt && Date.now() - lastSourceAt >= SOURCE_SETTLE_MS) break;
        await new Promise((resolve) => setTimeout(resolve, 60));
    }
    if (finished) return { ...(await full), complete: true };
    const partial = await build();
    if (partial.sources.length === 0) {
        // Nothing playable yet while backends are still working. Answering
        // "no sources" here is strictly worse than waiting: the player shows an
        // error and never learns about the files that were a second away.
        return { ...(await full), complete: true };
    }
    return { ...partial, complete: false, pending: full };
}

/**
 * Probes and enriches a list that came from somewhere else (CinePro's own
 * providers). Without this, a VixSrc master's real renditions and its audio
 * renditions (Italian default, English second) were invisible: the app only
 * learned them after playback started, and could not prefer a source by audio.
 */
async function verifySources(list) {
    const diagnostics = [];
    const verdicts = new Map();
    const targets = list.slice(0, 20);
    await Promise.all(
        targets.map(async (source) => {
            try {
                const verdict =
                    source.type === 'hls' ? await probeHls(source) : await probeProgressive(source);
                verdicts.set(source.url, verdict);
                if (verdict.dead) {
                    diagnostics.push({
                        code: 'PROVIDER_ERROR',
                        message: `${source.provider?.name ?? 'CinePro'}: ${source.quality} ${source.type} is not playable (${verdict.reason ?? 'no media'})`,
                        field: '',
                        severity: 'warning',
                    });
                }
            } catch {
                verdicts.set(source.url, { dead: false, verified: false });
            }
        }),
    );

    const out = [];
    for (const source of list) {
        const verdict = verdicts.get(source.url);
        if (verdict?.dead) continue;
        if (!Array.isArray(source.audio)) source.audio = [];
        if (verdict?.verified) {
            source.verified = true;
            if (verdict.quality) source.quality = verdict.quality;
            if (verdict.codec) source.codec = verdict.codec;
            if (verdict.heights?.length) source.heights = [...verdict.heights].sort((a, b) => b - a);
            if (verdict.audioCodecs?.length) source.audio_codecs = verdict.audioCodecs;
            for (const code of verdict.audio ?? []) {
                if (!source.audio.includes(code)) source.audio.push(code);
            }
        }
        out.push(source);
    }
    out.sort((a, b) => score(b) - score(a));
    return { sources: out, diagnostics };
}

module.exports = { resolveExternal, verifySources, ADAPTERS };
