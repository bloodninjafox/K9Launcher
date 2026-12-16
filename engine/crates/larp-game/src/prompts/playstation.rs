//! PlayStation button pictures are not drawn. This build shows key caps.

use super::{Glyph, Refusal};

pub(crate) fn playstation(
    _movie: &[u8],
    _glyph: &dyn Fn(char) -> Option<Glyph>,
) -> Result<Vec<u8>, Refusal> {
    Err(Refusal::NothingDrawn)
}
