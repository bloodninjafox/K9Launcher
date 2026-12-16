//! Optional RTXNTC pretranscoded cache. CUDA training and BC transcoding
//! happen offline. A miss always takes the original detiler.
use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{
    OnceLock,
    atomic::{AtomicUsize, Ordering::Relaxed},
};

use larp_formats::texture::Layout;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::Part;

const LIMIT: usize = 64;

fn verified(key: &str, mut bytes: Vec<u8>) -> Option<Vec<u8>> {
    use zlib_rs::crc32::crc32;
    let len = bytes.len().checked_sub(4)?;
    let crc = crc32(crc32(0, key.as_bytes()), &bytes[..len]);
    if bytes[len..] != crc.to_le_bytes() {
        return None;
    }
    bytes.truncate(len);
    Some(bytes)
}

pub(super) struct Cache {
    export: Option<PathBuf>,
    entries: HashMap<String, Vec<u8>>,
    captured: AtomicUsize,
    hits: AtomicUsize,
}

pub(super) fn cache() -> Option<&'static Cache> {
    static CACHE: OnceLock<Option<Cache>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let path = |name| {
                std::env::var_os(name)
                    .map(PathBuf::from)
                    .filter(|p| p.is_absolute() && p.is_dir())
            };
            let export = path("K9_NTC_CAPTURE");
            let mut entries = HashMap::new();
            if let Some(dir) = path("K9_NTC_DIR") {
                for item in std::fs::read_dir(dir)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .take(LIMIT)
                {
                    let p = item.path();
                    if p.extension().is_some_and(|s| s == "k9bc")
                        && item.file_type().is_ok_and(|t| t.is_file())
                        && item.metadata().is_ok_and(|m| m.len() <= 512 * 512 + 4)
                        && let Some(key) = p.file_stem().and_then(|s| s.to_str())
                        && let Ok(bytes) = std::fs::read(&p)
                        && let Some(bytes) = verified(key, bytes)
                    {
                        entries.insert(key.to_owned(), bytes);
                    }
                }
            }
            (export.is_some() || !entries.is_empty()).then(|| Cache {
                export,
                entries,
                captured: AtomicUsize::new(0),
                hits: AtomicUsize::new(0),
            })
        })
        .as_ref()
}

fn block_bytes(format: DXGI_FORMAT) -> Option<u32> {
    match format {
        DXGI_FORMAT_BC1_TYPELESS | DXGI_FORMAT_BC1_UNORM | DXGI_FORMAT_BC1_UNORM_SRGB => Some(8),
        DXGI_FORMAT_BC7_TYPELESS | DXGI_FORMAT_BC7_UNORM | DXGI_FORMAT_BC7_UNORM_SRGB => Some(16),
        _ => None,
    }
}

impl Cache {
    pub(super) fn upload(&self, l: &Layout, src: &[u8], p: &Part, dst: &mut [u8]) -> bool {
        if self.entries.is_empty() && self.captured.load(Relaxed) >= LIMIT {
            return false;
        }
        let f = p.footprint.Footprint;
        let Some(n) = block_bytes(f.Format) else {
            return false;
        };
        let Some(m) = l.mips.get(p.mip as usize) else {
            return false;
        };
        if !matches!(f.Width, 256 | 512)
            || f.Width != f.Height
            || f.Depth != 1
            || l.desc.block != 4
            || l.desc.element_bytes != n
            || l.desc.samples != 1
            || !l.addressable()
            || l.thick
            || m.tail.is_some()
            || p.slice != 0
            || l.slices != 1
            || m.width != f.Width / 4
            || m.height != f.Height / 4
            || m.depth != 1
            || f.RowPitch != m.width * n
            || p.rows != m.height
        {
            return false;
        }
        let Some(bytes) = src
            .get(m.offset as usize..)
            .and_then(|b| b.get(..m.pitch as usize * m.rows as usize * n as usize))
        else {
            return false;
        };
        let key = format!(
            "{}-{}-{}-{}-{}",
            f.Format.0,
            f.Width,
            l.desc.swizzle.0,
            m.pitch,
            blake3::hash(bytes)
        );
        if let Some(linear) = self.entries.get(&key)
            && linear.len() == dst.len()
        {
            dst.copy_from_slice(linear);
            if self.hits.fetch_add(1, Relaxed) == 0 {
                tracing::info!(target: "larp_gpu::performance", %key, "RTXNTC: first transcoded mip uploaded");
            }
            return true;
        }
        // Capture into normal RAM, never read back write-combined upload memory.
        if let Some(dir) = &self.export
            && self.captured.load(Relaxed) < LIMIT
            && let Ok(mut file) = std::fs::File::create_new(dir.join(format!("{key}.bc")))
        {
            let mut linear = vec![0; dst.len()];
            if l.detile(
                src,
                p.mip,
                p.slice,
                &mut linear,
                f.RowPitch as usize,
                dst.len(),
            )
            .is_ok()
            {
                dst.copy_from_slice(&linear);
                if file.write_all(&linear).is_ok() {
                    self.captured.fetch_add(1, Relaxed);
                }
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn corrupt_or_misnamed_blocks_cannot_replace_a_texture() {
        let mut bytes = b"456789".to_vec();
        bytes.extend_from_slice(&0xcbf43926u32.to_le_bytes());
        assert_eq!(verified("123", bytes.clone()).unwrap(), b"456789");
        assert!(verified("321", bytes.clone()).is_none());
        bytes[0] ^= 1;
        assert!(verified("123", bytes).is_none());
        assert!(verified("", vec![0; 3]).is_none());
    }

    #[test]
    fn only_supported_color_blocks_are_eligible() {
        assert_eq!(block_bytes(DXGI_FORMAT_BC1_UNORM_SRGB), Some(8));
        assert_eq!(block_bytes(DXGI_FORMAT_BC7_TYPELESS), Some(16));
        assert_eq!(block_bytes(DXGI_FORMAT_BC5_UNORM), None);
        assert_eq!(block_bytes(DXGI_FORMAT_R8G8B8A8_UNORM), None);
    }
}
