//! The coprocessors some cartridges carry, and how the console reaches them.

mod calendar;
pub mod cx4;
pub mod dsp1;
pub mod dsp2;
pub mod dsp3;
pub mod gsu;
pub mod rtc;
pub mod sa1;
pub mod sdd1;
mod sdd1_unpack;
pub mod spc7110;
mod spc7110_unpack;
pub mod srtc;
pub mod st018;
pub mod upd;

use cx4::Cx4;
use dsp1::Dsp1;
use dsp2::Dsp2;
use dsp3::Dsp3;
use gsu::Gsu;
use srtc::Srtc;
use sa1::Sa1;
use sdd1::Sdd1;
use spc7110::Spc7110;
use st018::St018;
use upd::{Model, Upd};

/// Which coprocessor a board has, by its header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    None,
    Dsp,
    SuperFx,
    Obc1,
    Sa1,
    Sdd1,
    Srtc,
    Spc7110 { rtc: bool },
    St010,
    St018,
    Cx4,
    /// One this crate has no support for, such as the Super Game Boy.
    Other,
}

impl Kind {
    /// The chip from the header's chipset byte and, for custom chips, its sub-type byte.
    pub fn from_header(chipset: u8, subtype: u8) -> Self {
        if chipset & 0x0F < 3 {
            return Kind::None;
        }
        match chipset >> 4 {
            0x0 => Kind::Dsp,
            0x1 => Kind::SuperFx,
            0x2 => Kind::Obc1,
            0x3 => Kind::Sa1,
            0x4 => Kind::Sdd1,
            0x5 => Kind::Srtc,
            0xF => match subtype {
                0x00 => Kind::Spc7110 { rtc: chipset == 0xF9 },
                0x01 => Kind::St010,
                0x02 => Kind::St018,
                0x10 => Kind::Cx4,
                _ => Kind::Other,
            },
            _ => Kind::Other,
        }
    }
}

/// The coprocessor's state, as a state keeps it: at most one is there.
#[derive(Default)]
pub struct Chips {
    pub sa1: Option<Box<Sa1>>,
    pub gsu: Option<Box<Gsu>>,
    pub gsu_ahead: gsu::Ahead,
    pub upd: Option<Box<Upd>>,
    /// The DSP-1, the DSP-2 and the DSP-3 without their program's dump.
    pub dsp1: Option<Box<Dsp1>>,
    pub dsp2: Option<Box<Dsp2>>,
    pub dsp3: Option<Box<Dsp3>>,
    pub cx4: Option<Box<Cx4>>,
    pub sdd1: Option<Box<Sdd1>>,
    pub spc7110: Option<Box<Spc7110>>,
    pub srtc: Option<Box<Srtc>>,
    pub st018: Option<Box<St018>>,
    /// The OBC1 keeps all it has in the board's RAM.
    pub obc1: bool,
    /// `upd` as at power on, for a console given its dump. A state may leave a stand-in in its place.
    pub dumped: Option<Box<Upd>>,
    /// The real time and the clock the chips last ran to: a clock chip's "now".
    pub real: RealTime,
    pub clock: u64,
    pub master_hz: u64,
}

crate::state::snapshot!(Chips {
    sa1: Option<Box<Sa1>>,
    gsu: Option<Box<Gsu>>,
    upd: Option<Box<Upd>>,
    dsp1: Option<Box<Dsp1>>,
    dsp2: Option<Box<Dsp2>>,
    dsp3: Option<Box<Dsp3>>,
    cx4: Option<Box<Cx4>>,
    sdd1: Option<Box<Sdd1>>,
    spc7110: Option<Box<Spc7110>>,
    srtc: Option<Box<Srtc>>,
    st018: Option<Box<St018>>,
} skip { gsu_ahead, obc1, dumped, real, clock, master_hz });

/// The real time as last told, in seconds since 1970, and the master clock then.
#[derive(Clone, Copy, Default, Debug)]
pub struct RealTime {
    pub unix: i64,
    pub clock: u64,
}

impl RealTime {
    /// The real time at master clock `clock`, which a loaded state can put before the telling.
    pub fn at(self, clock: u64, hz: u64) -> i64 {
        self.unix.saturating_add((clock.wrapping_sub(self.clock) as i64).div_euclid(hz.max(1) as i64))
    }
}

/// The dump of a program that is inside a cartridge's chip, not in the game's file.
///
/// How such a file is laid out:
/// - DSP-1 to DSP-4, ST010 and ST011: the program and then the data ROM, 8192 bytes together for a
///   DSP and 53248 for the others. An opcode has 3 bytes, and like the data's 2 they are either all
///   little-endian or all big-endian; big-endian opcodes can also be padded to 4 bytes. The DSP-1's
///   and the DSP-1B's can stand in for each other.
/// - ST018: the program's 128 KiB and then 32 KiB of data.
/// - CX4: its table of 1024 values, 3 bytes each, little-endian.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ChipDump {
    /// The name such a file goes by, such as `dsp4.rom`.
    pub name: &'static str,
    /// Its length in bytes. A longer file is taken as one with something after it, but
    /// for one padded as above.
    pub len: usize,
    /// Whether the game can't run without it. Where it can, this crate has something of its own
    /// that does what the chip's program does.
    pub needed: bool,
}

impl Chips {
    pub fn new(header: &crate::cart::Header, rom_len: usize, dump: Option<&[u8]>) -> Self {
        let pal = header.region == crate::cart::Region::Pal;
        let master_hz = if pal { crate::system::PAL_HZ } else { crate::system::NTSC_HZ } as u64;
        let mut chips = Self { master_hz, ..Self::default() };
        match header.chip {
            Kind::Sa1 => chips.sa1 = Some(Box::new(Sa1::new(pal))),
            // A ROM past 1 MiB needs the GSU-2.
            Kind::SuperFx => chips.gsu = Some(Box::new(Gsu::new(if rom_len > 0x10_0000 { 4 } else { 1 }))),
            Kind::Dsp | Kind::St010 => {
                match (header.upd_model(), dump) {
                    (Some(model), Some(dump)) if dump.len() >= model.dump_len() => {
                        let upd = Upd::new(model, dump, master_hz);
                        chips.dumped = Some(Box::new(upd.fresh()));
                        chips.upd = Some(Box::new(upd));
                    }
                    (Some(Model::Dsp2), None) => chips.dsp2 = Some(Box::default()),
                    (Some(Model::Dsp3), None) => chips.dsp3 = Some(Box::default()),
                    (Some(model), None) if model.has_stand_in() => chips.dsp1 = Some(Box::default()),
                    _ => {}
                }
            }
            Kind::St018 => {
                let dump = dump.filter(|dump| dump.len() >= st018::DUMP_LEN);
                chips.st018 = dump.map(|dump| Box::new(St018::new(dump, master_hz)));
            }
            Kind::Cx4 => chips.cx4 = Some(Box::new(Cx4::new(cx4::data_rom(dump).into()))),
            Kind::Sdd1 => chips.sdd1 = Some(Box::new(Sdd1::new())),
            Kind::Spc7110 { rtc } => chips.spc7110 = Some(Box::new(Spc7110::new(rtc))),
            Kind::Srtc => chips.srtc = Some(Box::default()),
            Kind::Obc1 => chips.obc1 = true,
            _ => {}
        }
        chips
    }

    /// The same chips at power on.
    pub fn fresh(&self, header: &crate::cart::Header, rom_len: usize) -> Self {
        let mut chips = Self::new(header, rom_len, None);
        if let Some(dumped) = &self.dumped {
            (chips.dsp1, chips.dsp2, chips.dsp3) = (None, None, None);
            chips.upd = Some(Box::new(dumped.fresh()));
            chips.dumped = Some(Box::new(dumped.fresh()));
        }
        chips.cx4 = self.cx4.as_ref().map(|cx4| Box::new(cx4.fresh()));
        chips.st018 = self.st018.as_ref().map(|st018| Box::new(st018.fresh()));
        chips.real = RealTime { unix: self.now(), clock: 0 };
        // The clock chips keep their time through a power cycle.
        if let (Some(new), Some(old)) = (&mut chips.srtc, &self.srtc) {
            new.offset = old.offset;
        }
        if let (Some(new), Some(old)) = (&mut chips.spc7110, &self.spc7110)
            && let Some(rtc) = &old.rtc
        {
            new.rtc = Some(rtc.restarted(self.now()));
        }
        chips
    }

    /// After a state is loaded: a state made with the dump on a console without one goes on
    /// with the stand-in, which knows none of what the chip was told but is told again as the
    /// game goes on (the DSP-2's one setting, for each picture). False if there is none, and for the
    /// DSP-3, which is told its map and lists only once. The other way round, the stand-in goes on,
    /// as a recording made with it needs; see `use_dump`.
    pub fn settle(&mut self, header: &crate::cart::Header) -> bool {
        if let Some(cx4) = &mut self.cx4 {
            cx4.loaded();
        }
        if self.upd.is_none() || self.dumped.is_some() {
            return true;
        }
        let upd = self.upd.take();
        if header.upd_model() == Some(Model::Dsp2) {
            self.dsp2 = upd.map(|_| Box::new(Dsp2::lost()));
            return true;
        }
        if header.upd_model() == Some(Model::Dsp3) {
            return false;
        }
        self.dsp1 = upd.map(|upd| Box::new(if upd.idle() { Dsp1::default() } else { Dsp1::lost(upd.clock()) }));
        header.upd_model().is_some_and(Model::has_stand_in)
    }

    /// Whether these, of a loaded and settled state, are the chips of the console `own` are of.
    pub fn those_of(&self, own: &Self, header: &crate::cart::Header) -> bool {
        let model = header.upd_model();
        let of = |kind| header.chip == kind;
        let clock = |chips: &Self| chips.spc7110.as_ref().is_some_and(|spc| spc.rtc.is_some());
        let stand_ins = [self.dsp1.is_some(), self.dsp2.is_some(), self.dsp3.is_some(), self.upd.is_some()];
        self.sa1.is_some() == of(Kind::Sa1)
            && self.gsu.is_some() == of(Kind::SuperFx)
            && self.cx4.is_some() == of(Kind::Cx4)
            && self.sdd1.is_some() == of(Kind::Sdd1)
            && self.srtc.is_some() == of(Kind::Srtc)
            && self.spc7110.is_some() == own.spc7110.is_some()
            && clock(self) == clock(own)
            // The ST018 has no stand-in: a state is for a console that has the dump if its own did.
            && self.st018.is_some() == own.st018.is_some()
            // The NEC DSP's program or one stand-in for it, the right one.
            && stand_ins.into_iter().filter(|&there| there).count() == own.any_upd() as usize
            && self.upd.iter().zip(&own.dumped).all(|(upd, dumped)| upd.is_like(dumped))
            && (self.dsp2.is_none() || model == Some(Model::Dsp2))
            && (self.dsp3.is_none() || model == Some(Model::Dsp3))
            && (self.dsp1.is_none() || matches!(model, Some(Model::Dsp1 | Model::Dsp1b)))
    }

    /// Goes from the stand-in, which a state brought, to the program of the dump the console has.
    /// Amid a transfer the stand-in stays, and the DSP-3's always, as the dump would miss what the
    /// game told it.
    pub fn use_dump(&mut self, clock: u64) {
        let Some(dumped) = &self.dumped else {
            return;
        };
        let told: &[u8] = match (&self.dsp1, &self.dsp2) {
            (Some(dsp1), _) if dsp1.idle() => &[],
            (_, Some(dsp2)) if dsp2.idle() => &dsp2.told(),
            _ => return,
        };
        let mut upd = dumped.started(clock);
        upd.tell(told);
        self.upd = Some(Box::new(upd));
        (self.dsp1, self.dsp2) = (None, None);
    }

    /// Whether there is an uPD77C25 or uPD96050, by its dump or a stand-in.
    pub fn any_upd(&self) -> bool {
        self.upd.is_some() || self.dsp1.is_some() || self.dsp2.is_some() || self.dsp3.is_some()
    }

    pub fn any(&self) -> bool {
        self.sa1.is_some()
            || self.gsu.is_some()
            || self.any_upd()
            || self.cx4.is_some()
            || self.sdd1.is_some()
            || self.spc7110.is_some()
            || self.srtc.is_some()
            || self.st018.is_some()
            || self.obc1
    }

    /// The real time now, as the clock chips see it.
    pub fn now(&self) -> i64 {
        self.real.at(self.clock, self.master_hz)
    }

    /// What the clock chip's battery keeps, as a save file has it; empty without a clock chip.
    pub fn clock_save(&self) -> Vec<u8> {
        if let Some(srtc) = &self.srtc {
            return srtc.offset.to_le_bytes().to_vec();
        }
        self.spc7110.as_ref().and_then(|s| s.rtc.as_ref()).map_or(Vec::new(), |rtc| rtc.kept.to_bytes().to_vec())
    }

    /// Takes it back; a save of another length is one without the clock.
    pub fn load_clock_save(&mut self, save: &[u8]) {
        if let (Some(srtc), Ok(offset)) = (&mut self.srtc, save.try_into()) {
            srtc.offset = i64::from_le_bytes(offset);
        }
        if let (Some(rtc), Ok(kept)) = (self.spc7110.as_mut().and_then(|s| s.rtc.as_mut()), save.try_into()) {
            rtc.kept = rtc::RtcKept::from_bytes(kept);
        }
    }
}

/// The dump that a game with this header takes, if any.
pub fn dump_of(header: &crate::cart::Header) -> Option<ChipDump> {
    match header.chip {
        Kind::Cx4 => Some(ChipDump { name: "cx4.rom", len: 3072, needed: false }),
        Kind::St018 => Some(ChipDump { name: st018::FILE, len: st018::DUMP_LEN, needed: true }),
        _ => header.upd_model().map(|m: Model| ChipDump { name: m.file(), len: m.dump_len(), needed: !m.has_stand_in() }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dump_put_in_is_told_the_transparent_colour() {
        // A program that takes two bytes and gives the second back.
        let ops = [0xC1_0007u32, 0x80, 0x97_C008, 0x81, 0x97_C010, 0x82, 0x97_C018, 0x26, 0x97_C020];
        let mut dump: Vec<u8> = ops.iter().flat_map(|op| op.to_le_bytes()[..3].to_vec()).collect();
        dump.resize(Model::Dsp2.dump_len(), 0);
        let dumped = Some(Box::new(Upd::new(Model::Dsp2, &dump, 21_477_272)));
        let mut chips = Chips { dumped, dsp2: Some(Box::default()), ..Chips::default() };
        chips.dsp2.as_mut().unwrap().write_dr(0x03);
        chips.use_dump(5_000_000);
        assert!(chips.upd.is_none(), "amid a command it stays");
        chips.dsp2.as_mut().unwrap().write_dr(0x0A);
        chips.use_dump(5_000_000);
        assert!(chips.dsp2.is_none());
        assert_eq!(chips.upd.unwrap().read_dr(), 0x0A);
    }

    #[test]
    fn the_real_time_never_goes_back_when_told_each_frame() {
        // A console a little fast for its real time, or slow, and frames that end anywhere in a second.
        for (hz, frame) in [(1000, 17), (1000, 16), (900, 17), (1100, 17)] {
            let (mut real, mut last) = (RealTime::default(), 0);
            for i in 0..2000 {
                let clock = 130 + i * frame;
                real = RealTime { unix: (i * 1000 / 60) as i64 / 1000, clock };
                for at in [real.at(clock, hz), real.at(clock + frame - 1, hz)] {
                    assert!((last..=last + 1).contains(&at), "{hz} {frame} {i}");
                    last = at;
                }
            }
            assert_eq!(last, 33, "{real:?}");
        }
    }

    #[test]
    fn the_real_time_follows_the_clock_untold() {
        let real = RealTime { unix: 100, clock: 5000 };
        assert_eq!([4999, 5000, 5999, 6000, 3999].map(|clock| real.at(clock, 1000)), [99, 100, 100, 101, 98]);
    }
}
