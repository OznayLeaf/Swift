// Reason: Android has no Redis daemon and the engine must never load a Redis
// client. esbuild aliases `ioredis` to this stub so the package cannot reach
// the bundle; Swift always uses CinePro's built-in in-memory cache.
export class Redis {
    constructor() {
        throw new Error('ioredis is excluded from the Swift engine bundle (in-memory cache only)');
    }
}

export default { Redis };
