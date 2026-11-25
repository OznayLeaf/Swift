/**
 * Build-time transform for @omss/framework's compiled TMDBService.
 *
 * `validateTVEpisode` used the EPISODE's name as the result `title`, and
 * `getMediaObject('tv', …)` copies that into `media.title`, which every provider
 * searches by. So a request for Game of Thrones S1E1 asked all fourteen
 * providers for a show called "Winter Is Coming" and every one of them returned
 * nothing: no TV episode in the app ever had a source, while movies (whose
 * media object carries the film title) resolved normally.
 *
 * The show's own name and first air date are the values the providers need.
 * Both replacements assert they matched, so a framework update fails the build
 * instead of silently bringing back the bug.
 */

const TARGET = /@omss\/framework\/dist\/services\/tmdb\.service\.js$/;

function replaceOnce(source, search, replacement, label) {
    const first = source.indexOf(search);
    if (first === -1) {
        throw new Error(`[patch framework-tv-title] anchor not found: ${label}`);
    }
    if (source.indexOf(search, first + 1) !== -1) {
        throw new Error(`[patch framework-tv-title] anchor is not unique: ${label}`);
    }
    return source.slice(0, first) + replacement + source.slice(first + search.length);
}

export function transformTvTitle(source) {
    let out = replaceOnce(
        source,
        `                const result = {
                    exists: true,
                    released: aired,
                    releaseDate: episodeData.air_date,
                    title: episodeData.name,`,
        `                const result = {
                    exists: true,
                    released: aired,
                    // The show's name and first air date, not the episode's:
                    // providers search by \`media.title\`.
                    releaseDate: tvResult.releaseDate,
                    title: tvResult.title || episodeData.name,`,
        'aired episode result',
    );
    out = replaceOnce(
        out,
        `                    title: episodeData.name ?? '',`,
        `                    releaseDate: tvResult.releaseDate,
                    title: tvResult.title || episodeData.name || '',`,
        'unaired episode result',
    );
    return out;
}

export function frameworkTvTitlePlugin() {
    return {
        name: 'swift-framework-tv-title-patch',
        setup(build) {
            build.onLoad({ filter: /tmdb\.service\.js$/ }, async (args) => {
                if (!TARGET.test(args.path.replace(/\\/g, '/'))) return undefined;
                const fs = await import('node:fs/promises');
                const source = await fs.readFile(args.path, 'utf8');
                return { contents: transformTvTitle(source), loader: 'js' };
            });
        },
    };
}
