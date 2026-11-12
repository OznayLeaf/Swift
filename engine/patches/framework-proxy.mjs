/**
 * Build-time transform for @omss/framework's compiled ProxyService.
 *
 * CinePro's proxy already rewrites HLS manifests, but four things break
 * playback inside the app (architecture.md §8 rule 3):
 *
 *  1. A playlist is only detected from the Content-Type header or an .m3u8/.mpd
 *     URL suffix. Origins frequently serve a playlist with the wrong type or a
 *     disguised URL, so the body is sniffed for #EXTM3U as well — and, just as
 *     important, that sniff is the *only* test. VixSrc serves encrypted MPEG-TS
 *     segments as `video/.../0000-0250.html` with `Content-Type: text/html`, so
 *     trusting the header rewrote binary segments and turned them into garbage
 *     ("Cannot find sync byte. Most likely not a Transport Stream").
 *  2. Child URIs are resolved against the requested URL, not the URL after
 *     redirects, so protocol/root-relative children resolve against the wrong
 *     origin.
 *  3. The rewritten body changes length but the upstream Content-Length is
 *     forwarded, which truncates or hangs the response.
 *  4. The proxy will fetch any URL it is handed, including loopback/private
 *     addresses. A loopback-only engine must not be usable as an SSRF hop.
 *
 * Every replacement asserts it matched; if CinePro or the framework changes,
 * the engine build fails loudly instead of silently shipping a broken proxy.
 */

const TARGET = /@omss\/framework\/dist\/services\/proxy\.service\.js$/;

function replaceOnce(source, search, replacement, label) {
    const first = source.indexOf(search);
    if (first === -1) {
        throw new Error(`[patch framework-proxy] anchor not found: ${label}`);
    }
    if (source.indexOf(search, first + 1) !== -1) {
        throw new Error(`[patch framework-proxy] anchor is not unique: ${label}`);
    }
    return source.slice(0, first) + replacement + source.slice(first + search.length);
}

export function transformProxyService(source) {
    let out = source;

    // 1 + 3: sniff playlists by body, resolve against the post-redirect URL, and
    // report the length of the body we actually send.
    const bufferedAnchor = `        const contentType = response.headers.get('content-type') ?? '';
        let responseData = Buffer.from(await response.arrayBuffer());
        if (this.isManifestFile(contentType, proxyData.url)) {
            const manifestContent = responseData.toString('utf-8');
            const rewrittenContent = this.rewriteManifest(manifestContent, proxyData.url, proxyData.headers);
            responseData = Buffer.from(rewrittenContent, 'utf-8');
        }`;

    const bufferedReplacement = `        const contentType = response.headers.get('content-type') ?? '';
        let responseData = Buffer.from(await response.arrayBuffer());
        let __forcedType = null;
        // Only decode as text when the body actually starts like a playlist:
        // the Content-Type header lies often enough to corrupt binary media.
        const __text = responseData.toString('utf-8');
        const __looksLikePlaylist = /^(?:\uFEFF)?\s*#EXTM3U/.test(__text);
        if (__looksLikePlaylist) {
            // decodeURIComponent avoids percent-encoding drift in child URLs.
            const __base = response.url || proxyData.url;
            // Subtitle playlists wrap one WebVTT file in an HLS manifest, which
            // the app's subtitle renderer cannot parse. Hand back the file.
            const __lines = __text.split(String.fromCharCode(10)).map((line) => line.trim());
            const __segment = __lines.find((line) => line.length > 0 && line.charAt(0) !== '#');
            if (__segment && __segment.indexOf('.vtt') !== -1) {
                const __childUrl = new URL(__segment, __base).toString();
                const __child = await fetch(__childUrl, {
                    headers: {
                        ...(proxyData.headers ?? {}),
                        'User-Agent': proxyData.headers?.['User-Agent'] ?? 'Mozilla/5.0',
                    },
                });
                responseData = Buffer.from(await __child.arrayBuffer());
                __forcedType = 'text/vtt';
            }
            else {
                const rewrittenContent = this.rewriteManifest(__text, __base, proxyData.headers);
                // Subtitle renditions in the origin's manifest cannot be played
                // by the app (Media3 has no HLS text source), and the engine
                // already hands us the WebVTT tracks for the menu. Dropping the
                // renditions keeps the failing groups out of track selection.
                const __withoutSubs = rewrittenContent
                    .split(String.fromCharCode(10))
                    .filter((line) => !/^#EXT-X-MEDIA:.*TYPE=SUBTITLES/i.test(line))
                    .join(String.fromCharCode(10));
                responseData = Buffer.from(__withoutSubs, 'utf-8');
            }
        }`;

    out = replaceOnce(out, bufferedAnchor, bufferedReplacement, 'buffered manifest rewrite');

    const lengthAnchor = `            'Content-Disposition': 'inline',
            'Accept-Ranges': 'bytes',
            'Cache-Control': response.headers.get('cache-control') ?? 'public, max-age=7200',
        };
        const contentLength = response.headers.get('content-length');
        if (contentLength) {
            headersOut['Content-Length'] = contentLength;
        }`;

    const lengthReplacement = `            'Content-Disposition': 'inline',
            'Accept-Ranges': 'bytes',
            'Cache-Control': response.headers.get('cache-control') ?? 'public, max-age=7200',
        };
        // Rewritten bodies change length: always report what we actually send.
        headersOut['Content-Length'] = String(responseData.length);`;

    out = replaceOnce(out, lengthAnchor, lengthReplacement, 'buffered content-length');

    // 4: refuse loopback / private / link-local proxy targets (SSRF guard).
    const decodeAnchor = `        const proxyData = ProxyService.decodeProxyData(encodedData);`;
    const decodeReplacement = `        const proxyData = ProxyService.decodeProxyData(encodedData);
        ProxyService.assertPublicTarget(proxyData.url);`;
    out = replaceOnce(out, decodeAnchor, decodeReplacement, 'ssrf guard call');

    // Append the guard implementation to the class body.
    const classEnd = `    static decodeProxyData(encodedData) {`;
    const guard = `    static assertPublicTarget(rawUrl) {
        let host;
        try {
            host = new URL(rawUrl).hostname.toLowerCase();
        }
        catch {
            throw new OMSSError('INVALID_PARAMETER', 'Invalid proxy target URL', 400, {});
        }
        const private4 = /^(127\\.|10\\.|192\\.168\\.|169\\.254\\.|172\\.(1[6-9]|2\\d|3[01])\\.|0\\.)/;
        if (host === 'localhost' || host === '::1' || host === '[::1]' || host === '0.0.0.0' || private4.test(host)) {
            throw new OMSSError('INVALID_PARAMETER', 'Refusing to proxy to a loopback or private address', 400, {});
        }
    }
    static decodeProxyData(encodedData) {`;

    out = replaceOnce(out, classEnd, guard, 'ssrf guard implementation');

    // 5: a subtitle playlist unwrapped to its WebVTT file must be labelled as
    // WebVTT, not as the mpegurl manifest it arrived as.
    const typeAnchor = '            contentType: contentType || this.getMimeType(proxyData.url),';
    const typeReplacement = '            contentType: __forcedType || contentType || this.getMimeType(proxyData.url),';
    out = replaceOnce(out, typeAnchor, typeReplacement, 'buffered content-type');

    return out;
}

/** esbuild plugin that applies the transform to the framework proxy module. */
export function frameworkProxyPlugin() {
    return {
        name: 'swift-framework-proxy-patch',
        setup(build) {
            build.onLoad({ filter: /proxy\.service\.js$/ }, async (args) => {
                if (!TARGET.test(args.path.replace(/\\/g, '/'))) return undefined;
                const fs = await import('node:fs/promises');
                const source = await fs.readFile(args.path, 'utf8');
                return { contents: transformProxyService(source), loader: 'js' };
            });
        },
    };
}
