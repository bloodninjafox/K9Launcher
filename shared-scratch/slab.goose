extern fn k9_slab_address(storage: u8[:]) -> u64;

// Independent 64-bit lease maps keep small pipeline records from
// fragmenting the runs used by the larger DXIL restores.
const BANK_BYTES = 64 * 16 * 1024;
const ARENA_BYTES = 2 * BANK_BYTES;
var slab: u8[>..] = [];

// Native workers borrow disjoint ranges. Publish them only after
// sizing this owner and keep them valid until the worker leases have drained.
export fn k9_slab_open() -> u64 {
    if slab.len == 0 { slab.resize(ARENA_BYTES, 0); }
    return k9_slab_address(slab);
}

export fn k9_slab_size() -> i64 { return slab.len; }

// A byte per size class, then one short tag per recent stream request.
// A collision admits an extra record. The renderer still compares full keys.
const HISTORY = 262144;
var stream: u8[>..] = [];

export fn k9_stream_open() -> u64 {
    if stream.len == 0 {
        stream.resize(64 + HISTORY, 0);
        for i in 0..32 {
            stream[i] = 1;
            // Keep small decoded items immediately. Larger ones must recur.
            if i >= 13 { stream[i + 32] = 1; }
        }
    }
    return k9_slab_address(stream);
}

export fn k9_stream_size() -> i64 { return stream.len; }
