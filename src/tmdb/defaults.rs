//! Built-in TMDb credentials (architecture.md §7).
//!
//! The app talks to TMDb with the v4 read access token below, sent as
//! `Authorization: Bearer`. CinePro Core, however, calls the v3 endpoints with
//! `?api_key=`, so the engine needs the v3 key. TMDb's v4 token carries the
//! account's v3 key in its `aud` claim, so `DEFAULT_TMDB_V3_KEY` is that value —
//! verified against the live API (HTTP 200 on /3/movie/550).

/// Used by the app for every TMDb request.
pub const DEFAULT_TMDB_TOKEN: &str = "eyJhbGciOiJIUzI1NiJ9.eyJhdWQiOiIwZGI2ZmViZjUzN2FkYWMyZDU5MGUwNzU3ZmNkZmI4OSIsIm5iZiI6MTc3MDExOTI1Ny43MTgwMDAyLCJzdWIiOiI2OTgxZTA1OTliODY1MWNmMDhlOTFhN2QiLCJzY29wZXMiOlsiYXBpX3JlYWQiXSwidmVyc2lvbiI6MX0.wM0R2hPneEqdEc8gLkwE2-MqlMVVXwR6-Zpw81Ol65I";

/// Passed to the embedded engine as `TMDB_API_KEY` (v3 API key form).
pub const DEFAULT_TMDB_V3_KEY: &str = "0db6febf537adac2d590e0757fcdfb89";
