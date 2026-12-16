//! The renderer chooses its mode once. Exercise both choices in an isolated process.
use larp_shader::emit::{raw_reflection_for, rr_enabled, rules_for, set_rr_enabled};

#[test]
fn active_renderer_selects_resolves_and_cache_keys() {
    let mut header = [0u8; 32];
    header[..4].copy_from_slice(b"DXBC");
    header[24] = 32;
    let resolves = [
        [0xcd, 0x20, 0x65, 0xfd, 0xd2, 0x92, 0x7b, 0x7a, 0x24, 0x73, 0xaa, 0x25, 0xd6, 0x88, 0xcf, 0x14],
        [0x5f, 0x1d, 0x2f, 0x31, 0x5d, 0x91, 0xa7, 0x86, 0x18, 0x33, 0x66, 0xa8, 0x09, 0x93, 0xc7, 0x85],
        [0x69, 0xc8, 0xca, 0x4f, 0x25, 0x30, 0xb5, 0x64, 0x81, 0x86, 0x1f, 0x58, 0x57, 0x13, 0xbc, 0xe7],
    ];
    assert!(!rr_enabled());
    for digest in resolves {
        header[4..20].copy_from_slice(&digest);
        let normal = rules_for(&header);
        assert!(!raw_reflection_for(&header));
        set_rr_enabled(true);
        assert!(rr_enabled());
        assert!(raw_reflection_for(&header));
        assert_ne!(normal, rules_for(&header));
        assert!(!raw_reflection_for(&header[..19]));
        header[4] ^= 1;
        assert!(!raw_reflection_for(&header));
        header[4] ^= 1;
        set_rr_enabled(false);
        assert_eq!(normal, rules_for(&header));
    }
}
