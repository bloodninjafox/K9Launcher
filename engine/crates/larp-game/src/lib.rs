//! Everything specific to the title: its container formats, build
//! identities, and the hooks we place in its code (located by per-build
//! offsets or byte-pattern signatures).

pub mod hooks;
pub mod mips;
pub mod prompts;
pub mod settings;
pub mod sgd5;
pub mod subrender;

/// A single checked byte patch applied to the mapped title image before execution.
#[derive(Debug, Clone, Copy)]
pub struct CodePatch {
    pub name: &'static str,
    pub rva: usize,
    pub expect: &'static [u8],
    pub write: &'static [u8],
}

const HALF_GRID: &[u8] = &[1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0];
const FULL_GRID: &[u8] = &[0; 12];

/// A specific build of the title executable we know how to run.
#[derive(Debug, Clone, Copy)]
pub struct KnownBuild {
    /// Our own label, e.g. "1.0.0 retail".
    pub label: &'static str,
    /// BLAKE3 of the original executable, hex.
    pub blake3: &'static str,
    /// Title patches for DLSS Ray Reconstruction (`LARP_RR=1`): disable
    /// separate reflection filters and shadow denoising, bypass reflection
    /// history, trace opaque reflections at full resolution, and disable
    /// opaque screen-space tracing.
    pub rr_patches: &'static [CodePatch],
}

/// Builds we support.
pub const KNOWN_BUILDS: &[KnownBuild] = &[KnownBuild {
    label: "Xbox Series master",
    blake3: "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93",
    rr_patches: &[
        // `seta` -> `mov byte, 0` in the settings loader: the reflections
        // take the plain resolve in place of the spatial filter path.
        CodePatch {
            name: "reflections: spatial filter off",
            rva: 0x15e_b674,
            expect: &[0x0f, 0x97, 0x05, 0xdd, 0x28, 0x56, 0x05],
            write: &[0xc6, 0x05, 0xdd, 0x28, 0x56, 0x05, 0x00],
        },
        // The profile's blur count -> 0: no bilateral blur, no history update.
        CodePatch {
            name: "reflections: blur count 0",
            rva: 0x1ee_d726,
            expect: &[0x8b, 0x8d, 0x38, 0x01, 0x00, 0x00],
            write: &[0x31, 0xc9, 0x0f, 0x1f, 0x40, 0x00],
        },
        // The two calls of the shadow mask's denoise stage (its passes 12 to
        // 21, in place): the lighting reads the traced mask.
        CodePatch {
            name: "shadows: denoise stage not called",
            rva: 0x142_8187,
            expect: &[0xe8, 0xa4, 0x22, 0x00, 0x00],
            write: &[0x0f, 0x1f, 0x44, 0x00, 0x00],
        },
        CodePatch {
            name: "shadows: denoise stage not called (second mask)",
            rva: 0x142_81d4,
            expect: &[0xe8, 0x57, 0x22, 0x00, 0x00],
            write: &[0x0f, 0x1f, 0x44, 0x00, 0x00],
        },
        // The `je` past the camera-cut branch of the reflections' frame setup:
        // their history is invalid every frame.
        CodePatch {
            name: "reflections: camera cut each frame",
            rva: 0x22_af09,
            expect: &[0x0f, 0x84, 0x03, 0x01, 0x00, 0x00],
            write: &[0x66, 0x0f, 0x1f, 0x44, 0x00, 0x00],
        },
        CodePatch { name: "full-resolution reflection trace", rva: 0x6b4_d780, expect: HALF_GRID, write: FULL_GRID },
        CodePatch { name: "full-resolution reflection trace", rva: 0x6b4_d880, expect: HALF_GRID, write: FULL_GRID },
        CodePatch { name: "full-resolution reflection trace", rva: 0x6b4_d980, expect: HALF_GRID, write: FULL_GRID },
        CodePatch {
            name: "opaque reflections without screen-space tracing",
            rva: 0x359_2879,
            expect: &[0x0f, 0x93, 0xc0],
            write: &[0xb0, 0x00, 0x90],
        },
    ],
}];

/// Looks up a build by the BLAKE3 hash of its executable.
pub fn identify(blake3_hex: &str) -> Option<&'static KnownBuild> {
    KNOWN_BUILDS
        .iter()
        .find(|b| b.blake3.eq_ignore_ascii_case(blake3_hex))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rr_patches_have_matching_lengths() {
        for build in KNOWN_BUILDS {
            for patch in build.rr_patches {
                assert!(!patch.write.is_empty(), "{}", patch.name);
                assert_eq!(patch.expect.len(), patch.write.len(), "{}", patch.name);
            }
        }
    }

    #[test]
    fn full_grid_replaces_three_aligned_u32_fields_per_preset() {
        let patches: Vec<_> = KNOWN_BUILDS[0]
            .rr_patches
            .iter()
            .filter(|patch| patch.name == "full-resolution reflection trace")
            .collect();
        assert_eq!(patches.len(), 3);
        for patch in patches {
            assert!(patch.rva.is_multiple_of(4));
            assert_eq!(patch.expect, [1_u32.to_le_bytes(); 3].concat());
            assert_eq!(patch.write, [0_u32.to_le_bytes(); 3].concat());
        }
    }
}
