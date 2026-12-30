//! What [`Snes::fine_frame`] draws from, for a host that has its GPU do it. Most hosts need none of it.
//!
//! For each of the console's dots the GPU first works out what the console drew there, from a line's
//! first entry in [`FineScene::places`], and compares it with [`Snes::frame`]. Where they are the same,
//! it draws the finer dots from the line's other entries. Where they differ, as the game changed the
//! video memory or a register after the line was drawn, it shows the frame's dot enlarged.

use crate::Snes;

pub use crate::ppu::FineScene;

/// What to draw `snes`'s last frame from with `scale` dots for each of the console's along both axes,
/// together with [`vram`] and [`Snes::frame`] as they are now. `None` where [`Snes::fine_frame`] gives
/// that, and also if the frame shows nothing that would be any finer than `frame` enlarged.
///
/// # Panics
///
/// As [`Snes::fine_frame`].
pub fn scene(snes: &Snes, scale: usize) -> Option<FineScene<'_>> {
    snes.system.ppu.fine_scene(snes.lines_shown(), scale)
}

/// The first 16384 words of the video memory, which are all that mode 7 reads: in the low byte of each
/// the map of the plane, 128 by 128 tiles, and in the high byte the tiles' dots.
pub fn vram(snes: &Snes) -> &[u16] {
    &snes.system.ppu.vram[..0x4000]
}
