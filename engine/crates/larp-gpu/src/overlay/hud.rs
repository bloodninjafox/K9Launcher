//! F9 only. Cache antialiased ASCII masks so a refresh needs no font or icon calls.
use super::{Band, Look, Panel, row_height, tone, top};
use std::sync::Mutex;
use windows::Win32::Foundation::{COLORREF, RECT, SIZE};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

const PAW: &[u8] = include_bytes!("paw.ico");
const FONTS: [(u32, i32); 5] = [(18, 400), (18, 600), (16, 700), (40, 700), (30, 600)];
const FIRST: u8 = b' ';
const COUNT: usize = 95;

struct Glyph {
    advance: usize, // half pixels
    mask: Vec<u8>,
}

struct Atlas {
    scale: f32,
    glyphs: Vec<Glyph>,
    icon: Vec<[u8; 3]>,
}

fn atlas(look: Look) -> Option<Atlas> {
    let side = look.px(32) as usize;
    let cell = look.px(66) as usize * 2;
    let stride = cell * 16;
    let height = cell * COUNT.div_ceil(16);
    let mut info = BITMAPINFO::default();
    info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
    info.bmiHeader.biWidth = stride as i32;
    info.bmiHeader.biHeight = -(height as i32);
    info.bmiHeader.biPlanes = 1;
    info.bmiHeader.biBitCount = 32;
    let mut bits = std::ptr::null_mut();
    // SAFETY: the temporary 32-bit top-down DIB has stride * height words.
    // Flush before each read. Release the private DC before its selected bitmap.
    unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return None;
        }
        let Ok(bmp) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(dc);
            return None;
        };
        let mut glyphs = Vec::with_capacity(COUNT * FONTS.len());
        let mut icon = Vec::with_capacity(side * side);
        if !bits.is_null() && !SelectObject(dc, bmp.into()).is_invalid() {
            SetTextColor(dc, COLORREF(0xffffff));
            SetBkColor(dc, COLORREF(0));
            for (size, weight) in FONTS {
                let font = CreateFontW(
                    -((2.0 * size as f32 * look.scale).round() as i32),
                    0,
                    0,
                    0,
                    weight,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    ANTIALIASED_QUALITY,
                    0,
                    w!("Segoe UI"),
                );
                if font.is_invalid() {
                    break;
                }
                let old = SelectObject(dc, font.into());
                let mut dims = [SIZE::default(); COUNT];
                let _ = PatBlt(dc, 0, 0, stride as i32, height as i32, BLACKNESS);
                for (i, dim) in dims.iter_mut().enumerate() {
                    let ch = [u16::from(FIRST) + i as u16];
                    if !GetTextExtentPoint32W(dc, &ch, dim).as_bool()
                        || !TextOutW(dc, ((i % 16) * cell) as i32, ((i / 16) * cell) as i32, &ch)
                            .as_bool()
                    {
                        dim.cx = 0;
                        break;
                    }
                }
                let _ = GdiFlush();
                SelectObject(dc, old);
                let _ = DeleteObject(font.into());
                let data = std::slice::from_raw_parts(bits.cast::<[u8; 4]>(), stride * height);
                for (i, dim) in dims.iter().enumerate() {
                    let (advance, h) = (dim.cx as usize, dim.cy as usize);
                    if advance == 0 || advance > cell || h == 0 || h > cell {
                        break;
                    }
                    let start = (i / 16 * stride + i % 16) * cell;
                    let mut mask = Vec::with_capacity(advance.div_ceil(2) * h.div_ceil(2));
                    for y in (0..h).step_by(2) {
                        for x in (0..advance).step_by(2) {
                            let j = start + y * stride + x;
                            let sum: u16 = [j, j + 1, j + stride, j + stride + 1]
                                .map(|k| u16::from(data[k][1]))
                                .into_iter()
                                .sum();
                            mask.push(((sum + 2) / 4) as u8);
                        }
                    }
                    glyphs.push(Glyph { advance, mask });
                }
            }
            // Single PNG resource after the ICO header and one directory entry.
            let n = (side * 2) as i32;
            if let Ok(paw) =
                CreateIconFromResourceEx(&PAW[22..], true, 0x30000, n, n, LR_DEFAULTCOLOR)
            {
                let _ = DrawIconEx(dc, 0, 0, paw, n, n, 0, None, DI_NORMAL);
                let _ = GdiFlush();
                let _ = DestroyIcon(paw);
                let data = std::slice::from_raw_parts(bits.cast::<[u8; 4]>(), stride * height);
                for y in 0..side {
                    for x in 0..side {
                        let j = 2 * (y * stride + x);
                        icon.push(std::array::from_fn(|c| {
                            let sum: u16 = [j, j + 1, j + stride, j + stride + 1]
                                .map(|k| u16::from(data[k][2 - c]))
                                .into_iter()
                                .sum();
                            ((sum + 2) / 4) as u8
                        }));
                    }
                }
            }
        }
        let _ = DeleteDC(dc);
        let _ = DeleteObject(bmp.into());
        (glyphs.len() == COUNT * FONTS.len()).then_some(Atlas {
            scale: look.scale,
            glyphs,
            icon,
        })
    }
}

pub(super) fn letter(
    panel: &Panel,
    look: Look,
    width: u32,
    _height: u32,
    pixels: &mut [[u8; 3]],
) -> bool {
    static CACHE: Mutex<Option<Atlas>> = Mutex::new(None);
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if cache.as_ref().is_none_or(|c| c.scale != look.scale) {
        *cache = atlas(look);
    }
    let Some(a) = cache.as_ref() else {
        return false;
    };
    let px = |n| look.px(n) as i32;
    let inset = px(look.margin);
    let end = width as i32 - inset;
    let side = look.px(32) as usize;
    for (y, line) in a.icon.chunks_exact(side).enumerate() {
        let p = (y + px(6) as usize) * width as usize + inset as usize;
        let d = (2 * y + 1) as f32 / side as f32 - 1.0;
        let half =
            ((0.43_f32.powi(2) - d * d * 0.25).max(0.0).sqrt() * side as f32).round() as usize;
        let range = (side / 2 - half)..(side / 2 + half);
        pixels[p..p + side][range.clone()].copy_from_slice(&line[range]);
    }
    let mut text = |s: &str, font: usize, color: [u8; 3], rect: RECT, right: bool| {
        let glyphs = s
            .bytes()
            .map(|b| &a.glyphs[font * COUNT + usize::from(b.clamp(FIRST, 126) - FIRST)]);
        let len: usize = glyphs.clone().map(|g| g.advance).sum();
        let mut cursor = if right {
            2 * rect.right - len as i32
        } else {
            2 * rect.left
        };
        for glyph in glyphs {
            // Round down so a right-aligned glyph with an odd advance fits.
            let x = cursor / 2;
            cursor += glyph.advance as i32;
            let w = glyph.advance.div_ceil(2);
            let h = glyph.mask.len() / w;
            let y = (rect.top + rect.bottom - h as i32) / 2;
            if x < rect.left || x + w as i32 > rect.right || y < 0 {
                continue;
            }
            for (row, alpha) in pixels
                .chunks_exact_mut(width as usize)
                .skip(y as usize)
                .zip(glyph.mask.chunks_exact(w))
            {
                for (dst, &a) in row[x as usize..].iter_mut().zip(alpha) {
                    if a == 0 {
                        continue;
                    }
                    for i in 0..3 {
                        dst[i] = ((u16::from(dst[i]) * u16::from(255 - a)
                            + u16::from(color[i]) * u16::from(a)
                            + 127)
                            / 255) as u8;
                    }
                }
            }
        }
    };

    let mut y = top(panel, &look);
    for row in &panel.rows {
        let next = y + row_height(&row.band, &look);
        for (i, span) in row.spans.iter().enumerate() {
            let right = i != 0;
            let mut box_ = RECT {
                left: inset,
                top: px(y),
                right: end,
                bottom: px(next),
            };
            let font = match row.band {
                Band::Title => {
                    box_.left += px(39);
                    if right { 2 } else { 1 }
                }
                Band::Head => {
                    let label = if right { "FRAME TIME" } else { "NATIVE FPS" };
                    text(
                        label,
                        2,
                        [208, 194, 214],
                        RECT {
                            top: px(y + 6),
                            bottom: px(y + 29),
                            ..box_
                        },
                        right,
                    );
                    box_.top = px(y + 22);
                    box_.bottom -= px(3);
                    if right { 4 } else { 3 }
                }
                Band::Selected => 2,
                _ => usize::from(right),
            };
            text(&span.text, font, tone(span.tone), box_, right);
        }
        y = next;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::super::{Row, Span, Tone};
    use super::*;

    #[test]
    fn right_aligned_labels_keep_the_final_glyph() {
        for scale in [0.5, 0.75, 1.0, 1.5, 2.0] {
            let look = Look {
                hud: true,
                margin: 18,
                row: 25,
                ..Look::corner(scale)
            };
            let width = look.px(420);
            let height = look.px(90);
            let mut pixels = vec![[0; 3]; (width * height) as usize];
            let span = |text: &str| Span {
                column: 0,
                text: text.into(),
                tone: Tone::Heading,
            };
            let panel = Panel {
                columns: 32,
                rows: vec![Row {
                    band: Band::Plain,
                    spans: vec![span(""), span("S")],
                }],
            };
            assert!(letter(&panel, look, width, height, &mut pixels));
            assert!(
                pixels
                    .chunks_exact(width as usize)
                    .any(|row| row[width as usize / 2..].iter().any(|p| p[0] > 0))
            );
        }
    }
}
