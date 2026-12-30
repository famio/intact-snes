//! A Super Nintendo Entertainment System (Super Famicom), in safe Rust that depends only on
//! [intact-arm](https://crates.io/crates/intact-arm), for a processor inside one cartridge, and
//! [intact-state](https://crates.io/crates/intact-state).
//!
//! ```no_run
//! use intact_snes::{Buttons, Snes};
//!
//! let mut snes = Snes::new(std::fs::read("game.sfc")?, None, 48_000)?;
//! if let Ok(save) = std::fs::read("game.srm") {
//!     snes.load_battery_save(&save)?;
//! }
//!
//! let mut audio = Vec::new();
//! for _ in 0..60 {
//!     snes.set_buttons(0, Buttons { start: true, ..Buttons::default() });
//!     snes.run_frame();
//!     let (_width, _height) = snes.size();
//!     let _rgba = snes.frame();
//!     snes.drain_audio(&mut audio);
//! }
//!
//! if let Some(save) = snes.battery_save() {
//!     std::fs::write("game.srm", save)?;
//! }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! # Chips in the cartridge
//!
//! Many cartridges have a processor of their own beside the ROM. Some of these run a program that
//! is inside the chip, not in the game's file. [`chip_dump`] tells whether a game has such a chip
//! and whether it needs a dump of the program; [`Snes::new`] takes the dump.
//!
//! # Clocks in the cartridge
//!
//! Two games have a clock (Daikaijuu Monogatari II and Tengai Makyou Zero). This crate never asks
//! the system for the time: for a game with a clock ([`Snes::has_clock`]) tell it with
//! [`Snes::set_wall_clock`] before each frame.
//!
//! # Finer pictures
//!
//! The ground of games such as racing ones, which the console turns and scales itself (mode 7),
//! can be drawn again with several dots for each of the console's: see [`Snes::fine_frame`], and
//! [`gpu`] for having a GPU do it.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

#[cfg(test)]
mod abuse_tests;
mod apu;
mod cart;
pub mod cheat;
mod chip;
#[cfg(test)]
mod console_tests;
mod cpu;
mod dma;
pub mod gpu;
#[cfg(test)]
mod irq_tests;
#[cfg(test)]
mod json;
mod ppu;
mod quick;
#[cfg(test)]
mod ram_code_tests;
mod resample;
#[cfg(test)]
mod rom_tests;
mod spc;
mod state;
mod system;
mod wait;

use cart::Cart;
use chip::RealTime;
use cpu::Cpu;
use resample::Resampler;
use state::{FORMAT, Header};
use system::System;

pub use cart::Region;
pub use chip::ChipDump;
pub use ppu::MOST_FINE;
pub use state::StateError;
pub use system::Buttons;

/// Why a game was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RomError {
    /// No cartridge holds this many bytes: under 32 KiB, or over 16 MiB.
    WrongSize(usize),
    /// The game can't run without this dump, and none was given.
    NoDump(ChipDump),
    /// What was given is too short to be this dump.
    WrongDump(ChipDump),
}

impl std::fmt::Display for RomError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::WrongSize(bytes) => write!(f, "no cartridge's ROM has {bytes} bytes"),
            Self::NoDump(dump) => write!(f, "the game needs its chip's program, {}", dump.name),
            Self::WrongDump(dump) => write!(f, "a dump of {} has {} bytes", dump.name, dump.len),
        }
    }
}

impl std::error::Error for RomError {}

/// Why a save was refused. The game keeps what it had.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SaveError {
    /// The cartridge keeps none.
    NoBattery,
    /// The cartridge keeps none of this many bytes.
    WrongSize(usize),
}

impl std::fmt::Display for SaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoBattery => f.write_str("the cartridge keeps no save"),
            Self::WrongSize(bytes) => write!(f, "the cartridge keeps no save of {bytes} bytes"),
        }
    }
}

impl std::error::Error for SaveError {}

/// Whether a save file of `len` bytes fits the game in `rom`, all of its file. For a file without a
/// copier's header its first 4 MiB and 64 KiB do as well, as the game's own header is there.
pub fn save_fits(rom: &[u8], len: usize) -> bool {
    cart::Header::read(cart::without_copier_header(rom)).save_fits(len)
}

/// The dump that the game in `rom` takes, all of its file: `None` for a game without a chip that
/// runs a program of its own.
pub fn chip_dump(rom: &[u8]) -> Option<ChipDump> {
    chip::dump_of(&cart::Header::read(cart::without_copier_header(rom)))
}

/// Where the CPU was at a taken branch or jump: its registers, what else a loop must come back
/// to, the system's effect count and the clock.
#[derive(Clone, Copy, Default)]
struct Spin {
    seen: bool,
    regs: [u16; 8],
    io: u64,
    effects: u32,
    held: u64,
    clock: u64,
    /// How far the I/O read since the one before lets a loop go.
    end: u64,
}

/// A console with a cartridge in.
pub struct Snes {
    cpu: Cpu,
    system: System,
    boot: Option<[u8; 64]>,
    /// The ROM's fingerprint, which a state carries to be loaded into this game alone.
    identity: u64,
    /// The last frame, RGBA8, `size` pixels.
    picture: Vec<u8>,
    size: (usize, usize),
    resampler: Resampler,
    samples: Vec<i16>,
    crop_overscan: bool,
    sample_rate: u32,
    resample_ratio: f64,
    cheats: Vec<cheat::Code>,
    /// For `wait`.
    rounds: wait::Rounds,
}

impl std::fmt::Debug for Snes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Snes").field("title", &self.title()).finish_non_exhaustive()
    }
}

impl Snes {
    /// Powers on with `rom` in, a game's file with or without a copier's header of 512 bytes. It
    /// runs in the console of the region its header names. `chip_dump` is the dump that
    /// [`chip_dump`](crate::chip_dump()) tells of, if there is one: a game that needs none runs
    /// without. One with a chip this crate has nothing for, such as the Super Game Boy, runs as if
    /// the chip weren't there, and so probably not far. `sample_rate` is that of the sound it makes, such as the audio device's 44100 or
    /// 48000.
    ///
    /// # Panics
    ///
    /// With a `sample_rate` of 0 or over 192000.
    pub fn new(rom: Vec<u8>, chip_dump: Option<&[u8]>, sample_rate: u32) -> Result<Self, RomError> {
        Self::power_up(rom, chip_dump, None, sample_rate)
    }

    /// As [`Snes::new`], with a dump of the program the console's sound module starts with, its
    /// IPL ROM. Without one it has a program of this crate's own, which does the same, but for
    /// its bytes and small differences in when, within its loops, it does what.
    ///
    /// # Panics
    ///
    /// With a `sample_rate` of 0 or over 192000.
    pub fn with_boot_rom(
        rom: Vec<u8>,
        chip_dump: Option<&[u8]>,
        boot_rom: &[u8; 64],
        sample_rate: u32,
    ) -> Result<Self, RomError> {
        Self::power_up(rom, chip_dump, Some(*boot_rom), sample_rate)
    }

    fn power_up(
        mut rom: Vec<u8>,
        chip_dump: Option<&[u8]>,
        boot: Option<[u8; 64]>,
        sample_rate: u32,
    ) -> Result<Self, RomError> {
        assert!((1..=192_000).contains(&sample_rate), "a sample rate of {sample_rate}");
        let copier = rom.len() - cart::without_copier_header(&rom).len();
        rom.drain(..copier);
        if !(0x8000..=0x100_0000).contains(&rom.len()) {
            return Err(RomError::WrongSize(rom.len()));
        }
        let header = cart::Header::read(&rom);
        let wanted = chip::dump_of(&header);
        // One for a game that takes none is passed over.
        let given = wanted.and(chip_dump);
        match (wanted, given) {
            (Some(wanted), Some(given)) if given.len() < wanted.len => return Err(RomError::WrongDump(wanted)),
            (Some(wanted), None) if wanted.needed => return Err(RomError::NoDump(wanted)),
            _ => {}
        }
        let cart = Cart::new(rom, header, given);
        let identity = state::fingerprint(&cart.rom);
        Ok(Self::with_cart(cart, boot, identity, sample_rate))
    }

    fn with_cart(cart: Cart, boot: Option<[u8; 64]>, identity: u64, sample_rate: u32) -> Self {
        let mut system = System::new(cart, boot.as_ref());
        let mut cpu = Cpu::new();
        cpu.reset(&mut system);
        let mut snes = Self {
            cpu,
            system,
            boot,
            identity,
            picture: Vec::new(),
            size: (256, 224),
            resampler: Resampler::new(sample_rate),
            samples: Vec::new(),
            crop_overscan: true,
            sample_rate,
            resample_ratio: 1.0,
            cheats: Vec::new(),
            rounds: wait::Rounds::default(),
        };
        snes.make_picture();
        snes
    }

    /// The same cartridge, with what its battery keeps, in a console just powered on: there is no
    /// reset button. What the host has set otherwise (buttons, cheats, the sound's rate, how
    /// pictures are made) stays.
    pub fn fresh(&self) -> Self {
        let mut cart = self.system.cart.fresh();
        cart.keep_ram(&self.system.cart);
        cart.set_battery_generation(self.save_generation());
        let mut snes = Self::with_cart(cart, self.boot, self.identity, self.sample_rate);
        snes.system.pads = self.system.pads;
        snes.crop_overscan = self.crop_overscan;
        snes.set_fine(self.system.ppu.fine.is_some());
        snes.set_resample_ratio(self.resample_ratio);
        snes.set_cheats(&self.cheats);
        snes
    }

    /// The game's name in its header, of 21 characters at most. One in katakana is all spaces, and
    /// so empty.
    pub fn title(&self) -> &str {
        &self.system.cart.header.title
    }

    /// The console the game runs in.
    pub fn region(&self) -> Region {
        self.system.cart.header.region
    }

    /// Holds these buttons on the pad in `port`, 0 or 1, from now on, and no others.
    ///
    /// # Panics
    ///
    /// With another `port`.
    pub fn set_buttons(&mut self, port: usize, buttons: Buttons) {
        self.system.pads[port] = buttons;
    }

    /// The buttons held on the pad in `port`, 0 or 1.
    ///
    /// # Panics
    ///
    /// With another `port`.
    pub fn buttons(&self, port: usize) -> Buttons {
        self.system.pads[port]
    }

    /// Runs until the next frame's picture is out, at the start of V-blank.
    pub fn run_frame(&mut self) {
        self.system.frame_done = false;
        // Where the CPU was at its last two taken branches or jumps.
        let mut spin = [Spin::default(); 2];
        let mut watch = quick::Watch::NONE;
        self.rounds.forget();
        while !self.system.frame_done {
            if quick::run(&mut self.cpu, &mut self.system, &mut watch) {
                spin = self.wait(spin);
                continue;
            }
            if self.system.frame_done {
                break;
            }
            if quick::block(&mut self.cpu, &mut self.system) {
                continue;
            }
            self.cpu.step(&mut self.system);
            if std::mem::take(&mut self.cpu.jumped) {
                let c = &self.cpu;
                let to = (c.pbr as u32) << 16 | c.pc as u32;
                if watch.seen(to, self.system.effects, c.a as u32, c.x as u32, c.y as u32) {
                    spin = self.wait(spin);
                }
            }
        }
        self.system.frame_over();
        self.make_picture();
        self.samples.clear();
        self.system.apu.io.catch_up();
        let dsp = &mut self.system.apu.io.dsp.samples;
        self.samples.extend_from_slice(dsp);
        dsp.clear();
        self.resampler.push(&self.samples);
    }

    /// The CPU may be in a loop that waits: goes on with it as long as it does.
    fn wait(&mut self, last: [Spin; 2]) -> [Spin; 2] {
        if wait::wait(&mut self.rounds, &mut self.cpu, &mut self.system) {
            return last;
        }
        if self.system.frame_done { last } else { self.spin(last) }
    }

    /// Whether the CPU is back at a taken branch with the registers it had at the last one, and
    /// nothing done in between but reads of ROM or WRAM: then it repeats the same steps until
    /// an event, and the system runs on to just before it in whole rounds.
    /// A loop may also take two rounds to come back, as one reading the V counter's low and
    /// high bytes in turn does.
    fn spin(&mut self, last: [Spin; 2]) -> [Spin; 2] {
        let c = &self.cpu;
        let flags = c.p as u16 | (c.e as u16) << 8 | (c.cli_delay as u16) << 9;
        let regs = [c.pc, c.pbr as u16 | (c.dbr as u16) << 8, c.a, c.x, c.y, c.s, c.d, flags];
        let system = &mut self.system;
        let now = Spin {
            seen: true,
            regs,
            io: system.spin_state(),
            effects: system.effects,
            held: system.held,
            clock: system.clock,
            end: system.take_loop_end(),
        };
        // How far the I/O read since each of the last two lets a loop go.
        let ends = [now.end, now.end.min(last[0].end)];
        for (was, end) in last.iter().zip(ends) {
            if was.seen && was.regs == now.regs && was.io == now.io && was.effects == now.effects {
                // Refreshes and HDMA in the round held it up; the loop's own period is without.
                let held = now.held - was.held;
                if system.skip_loop(now.clock - was.clock - held, was.clock, end, c.p & 0x04 != 0) {
                    // The loop came back to the round before too, as much later.
                    let skipped = system.clock - now.clock;
                    return [Spin { clock: system.clock, ..now }, Spin { clock: last[0].clock + skipped, ..last[0] }];
                }
                break;
            }
        }
        [now, last[0]]
    }

    /// The width and height of [`Snes::frame`] in pixels: 256 by 224, or 239 where the game shows
    /// more and [`Snes::set_crop_overscan`] lets it; for a frame with any line of 512 pixels, or an
    /// interlaced one, twice that both ways, for a pixel to keep its shape. It can change from
    /// frame to frame.
    pub fn size(&self) -> (usize, usize) {
        self.size
    }

    /// The last picture: [`Snes::size`] pixels from the top left, 4 bytes each (red, green, blue and
    /// an alpha of 255).
    pub fn frame(&self) -> &[u8] {
        &self.picture
    }

    /// Lays the frame out, as [`Snes::size`] has it.
    fn make_picture(&mut self) {
        let ppu = &self.system.ppu;
        let double = ppu.hires_shown || ppu.interlace_shown;
        let interlace = ppu.interlace_shown;
        let shown = self.lines_shown();
        let (first, lines) = (shown.start, shown.len());
        let width = if double { 512 } else { 256 };
        let height = if double { lines * 2 } else { lines };
        self.size = (width, height);
        self.picture.resize(width * height * 4, 0);
        for y in 0..height {
            let row = if interlace {
                first * 2 + y
            } else if double {
                (first + y / 2) * 2
            } else {
                (first + y) * 2
            };
            let src = &ppu.frame[row * ppu::WIDTH..(row + 1) * ppu::WIDTH];
            let dst = &mut self.picture[y * width * 4..(y + 1) * width * 4];
            let wide = ppu.wide[row];
            match (double, wide) {
                (true, true) => copy_pixels(dst, src.iter().copied()),
                (true, false) => copy_pixels(dst, src[..256].iter().flat_map(|&px| [px, px])),
                (false, true) => copy_pixels(dst, src.iter().skip(1).step_by(2).copied()),
                (false, false) => copy_pixels(dst, src[..256].iter().copied()),
            }
        }
    }

    /// The lines the PPU drew that the picture is of.
    fn lines_shown(&self) -> std::ops::Range<usize> {
        let all = self.system.ppu.lines_shown as usize;
        if self.crop_overscan && all > 224 { 8..232 } else { 0..all }
    }

    // A finer picture.

    /// Has what frames are drawn from kept, from the next one on, for [`Snes::fine_frame`] and
    /// [`gpu::scene`], or no longer. The frames themselves are the same.
    pub fn set_fine(&mut self, on: bool) {
        self.system.ppu.set_fine(on);
    }

    /// Draws the last frame with `scale` dots for each of the console's along both axes into `out`,
    /// in place of what it holds and as [`Snes::frame`] has them: mode 7's plane shows the finer for
    /// it, and all else is enlarged. Returns how many of the console's dots on such a plane were only
    /// enlarged too, for what they were drawn from having changed since. `None`, and `out` as it was,
    /// without [`Snes::set_fine`], until a whole frame has run since that or since a state was
    /// loaded, and for a frame larger than 256 pixels across ([`Snes::size`]).
    ///
    /// # Panics
    ///
    /// With a `scale` of 0 or over [`MOST_FINE`].
    pub fn fine_frame(&self, scale: usize, out: &mut Vec<u8>) -> Option<usize> {
        self.system.ppu.fine_frame(self.lines_shown(), &self.picture, scale, out)
    }

    /// Turns on these cheats, and off any others. Of an address the low 24 bits count. The Pro
    /// Action Replay's 7E000000, which fills up lists of codes, does nothing.
    pub fn set_cheats(&mut self, codes: &[cheat::Code]) {
        self.cheats = codes.to_vec();
        self.system.set_cheats(codes);
    }

    /// Whether a frame of 239 lines is cut to the 224 in its middle, about what a TV shows; it is
    /// from power on.
    pub fn set_crop_overscan(&mut self, crop: bool) {
        self.crop_overscan = crop;
        self.make_picture();
    }

    /// Appends the sound made since the last call, left and right in turn, mostly within -1 and 1. A
    /// host that plays none still has to call it, or the samples pile up.
    pub fn drain_audio(&mut self, out: &mut Vec<f32>) {
        self.resampler.drain(out);
    }

    /// The last frame's sound as the console's chip made it, 32000 times a second, left and right in
    /// turn.
    pub fn frame_samples(&self) -> &[i16] {
        &self.samples
    }

    /// Makes this many times the sample rate [`Snes::new`] was given, for a host to keep pace
    /// with its audio device's clock: from 1/2 to 2, and what is outside is brought in. What isn't a
    /// number, or is infinite, counts as 1.
    pub fn set_resample_ratio(&mut self, ratio: f64) {
        self.resample_ratio = ratio;
        self.resampler.set_ratio(ratio);
    }

    // Battery RAM.

    /// Changes whenever what [`Snes::battery_save`] gives does.
    pub fn save_generation(&self) -> u64 {
        self.system.cart.battery_generation()
    }

    /// What the battery keeps, to write to a save file; `None` for a cartridge without one. That is
    /// the cartridge's RAM, and then for one with a clock what the clock needs to go on (8 or 24
    /// bytes, in a form of this crate's own).
    pub fn battery_save(&self) -> Option<Vec<u8>> {
        (self.system.cart.header.battery_len() > 0).then(|| self.system.cart.battery())
    }

    /// Puts back what [`Snes::battery_save`] gave, before the game starts. That of a game with a
    /// clock may leave out the clock's part, as those of other emulators may.
    pub fn load_battery_save(&mut self, save: &[u8]) -> Result<(), SaveError> {
        let header = &self.system.cart.header;
        if header.battery_len() == 0 {
            return Err(SaveError::NoBattery);
        }
        if !header.save_fits(save.len()) {
            return Err(SaveError::WrongSize(save.len()));
        }
        self.system.cart.load_battery(save);
        if let Some(sa1) = &mut self.system.cart.chips.sa1 {
            sa1.wake();
        }
        Ok(())
    }

    /// Tells the cartridge's clock the time now, in seconds since the start of 1970 where the player
    /// is, not in UTC, as the game shows it. Call it before each frame, for a cartridge with a clock
    /// ([`Snes::has_clock`]). A game that is told none starts at 1970 and goes on with the console's
    /// own time. Times over 30,000 years away count as that far. What the player sets the clock to is kept as the difference from this,
    /// in the battery's save.
    pub fn set_wall_clock(&mut self, unix: i64) {
        let clock = self.system.clock;
        let unix = unix.clamp(-chip::rtc::FAR, chip::rtc::FAR);
        self.system.cart.chips.real = RealTime { unix, clock };
        self.system.cart.chips.clock = clock;
    }

    /// Whether the cartridge has a clock.
    pub fn has_clock(&self) -> bool {
        !self.system.cart.chips.clock_save().is_empty()
    }

    // States.

    /// Replaces `out` with a state of the whole console, sealed against damage, for a file. A state
    /// is for this version of the crate, and loads into the same game alone.
    pub fn save_state(&self, out: &mut Vec<u8>) {
        self.save(out, true);
    }

    /// The same without the seal, which takes most of the time: for a state the host keeps in memory
    /// and gives back to [`Snes::load_snapshot`] alone.
    pub fn save_snapshot(&self, out: &mut Vec<u8>) {
        self.save(out, false);
    }

    fn save(&self, out: &mut Vec<u8>, sealed: bool) {
        self.system.saving();
        let header = Header {
            model: (self.region() == Region::Pal) as u8,
            game: self.identity,
        };
        FORMAT.save(out, header, sealed, (&self.cpu, &self.system));
    }

    /// Returns to a state of this game, with [`Snes::frame`] as it is until the next one has run.
    /// After an error the console is as it was. A state made with a chip's dump also loads without
    /// it, and the other way round, but where the game can't go on so, which is
    /// [`StateError::Incompatible`].
    pub fn load_state(&mut self, state: &[u8]) -> Result<(), StateError> {
        self.load(state, true)
    }

    /// Returns to a state [`Snes::save_snapshot`] wrote.
    pub fn load_snapshot(&mut self, state: &[u8]) -> Result<(), StateError> {
        self.load(state, false)
    }

    /// Has a game whose state was made without its chip's dump go on with the one [`Snes::new`] was
    /// given, where it can; call it after loading the state. Until then it goes on with what this
    /// crate has in the program's place, as a recording made that way has to.
    pub fn use_dump(&mut self) {
        let clock = self.system.clock;
        self.system.cart.chips.use_dump(clock);
    }

    fn load(&mut self, state: &[u8], sealed: bool) -> Result<(), StateError> {
        let state = FORMAT.open(state, sealed)?;
        let header = state.header();
        if header.game != self.identity {
            return Err(StateError::OtherGame);
        }
        if header.model != (self.region() == Region::Pal) as u8 {
            return Err(StateError::Incompatible);
        }
        let mut cpu = Cpu::new();
        let mut system = System::new(self.system.cart.fresh(), self.boot.as_ref());
        state.load((&mut cpu, &mut system))?;
        let cart = &mut system.cart;
        if !cart.chips.settle(&cart.header) || !cart.chips.those_of(&self.system.cart.chips, &cart.header) {
            return Err(StateError::Incompatible);
        }
        if !system.sane() {
            return Err(StateError::Corrupt);
        }
        // By the state's clock, for the same play to see the same time again; till told anew.
        system.cart.chips.real = self.system.cart.chips.real;
        system.cart.chips.clock = system.clock;
        system.loaded();
        system.pads = self.system.pads;
        system.set_cheats(&self.cheats);
        system.ppu.go_on_from(&mut self.system.ppu);
        let (old, cart) = (&self.system.cart, &mut system.cart);
        // Moves on when the battery RAM differs, to a generation the host never saw.
        cart.set_battery_generation(old.battery_generation() + u64::from(cart.battery() != old.battery()));
        self.cpu = cpu;
        self.system = system;
        Ok(())
    }
}

/// Writes RGBA pixels out as bytes.
fn copy_pixels(dst: &mut [u8], src: impl Iterator<Item = u32>) {
    for (d, px) in dst.chunks_exact_mut(4).zip(src) {
        d.copy_from_slice(&px.to_le_bytes());
    }
}
