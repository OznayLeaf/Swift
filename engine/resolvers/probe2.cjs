(async () => {
  const V = '../.vendor/tmdb-embed-api/providers/';
  const c = require(V + 'castletv.js');
  const l = await c.getCastletvStreams(1263337, 'movie');
  const s = l[0];
  for (const [label, hdrs] of [['no-headers', {}], ['with-headers', s.headers]]) {
    const t = Date.now();
    const r = await fetch(s.url, { headers: hdrs });
    const b = await r.text();
    console.log('CASTLE', label, 'status', r.status, 'ms', Date.now() - t, 'extinf', b.includes('#EXTINF'), 'len', b.length);
  }
  const f = require(V + '4khdhub.js');
  const t0 = Date.now();
  const f4 = await f.get4KHDHubStreams(1263337, 'movie');
  console.log('4K count', f4.length, 'ms', Date.now() - t0);
  console.log(JSON.stringify(f4.slice(0, 2), null, 1).slice(0, 900));
})().catch((e) => console.log('ERR', e.message));
