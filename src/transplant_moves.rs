//! Tekken 2 move sets in OpenKumite's format (movesets/*.json, the schema of kumite_sim::data::Moveset).
//!
//! A transplanted fighter keeps Tekken 3's system (movement, sidesteps, guard, the throws' attempts, getting up: they
//! come from a Tekken 3 donor's set, its motions copied onto the Tekken 2 skeleton by joint name) and gets its own
//! Tekken 2 jumps, throws, hit reactions (`reactions`) and attacks: every move reachable from the Tekken 2 stance through the command lists (own
//! entries, the EXE's shared lists 0x80047488 called with 0xFFF3), with its motion, damage, active frames, hit level,
//! string links, END frames and recovery, and a strike path baked from its striking slots.
//!
//! Tekken 2 data (docs/reference/tekken2/engine.md §3):
//!   move (0x2C): +0 motion, +4 u16 posture (base in bits 0-2, 0x08 guard), +6 u16 hit mask (low nibble 2 = blocked
//!   standing, 1 = blocked crouching; 0x20 hits standing, 0x10 hits crouching), +8 command list, +0xC s16 next slot,
//!   +0xE u16 damage (low 12 bits), +0x14 u8 frame count (0 = the motion's), +0x23 / +0x24 first / last active frame,
//!   +0x25..+0x28 the striking slots. Common moves (slot | 0x40000000): EXE 0x80042864, their motions at 0x800D660C and
//!   their command lists at absolute EXE addresses.
//!   command entry (12 bytes, as Tekken 3's): cmd, req, cond, param, dest slot, transition, window, take-over.
//!   cmd: buttons in bits 0-3, 0x10 = press, directions in bits 5-13 (as Tekken 3); 0xFFFF END, 0xFFFE dash,
//!   0xFFFD backdash, 0xFFF3 call / 0xFFF2 return, 0xFFB3..0xFFF1 motion inputs; req: 1..0x18 only character req-1, 0x19..0x30 not character
//!   req-0x19, 0x31.. opponent is character req-0x31.
//!
//! Not taken from Tekken 2 yet: entries with a condition Tekken 3 has no match for (`cond3`), jumps with the back turned.

use crate::export_characters::{BLOCK0, Decoder, Disc, Trig, clip_tracks, off};
use crate::transplant::T2_TO_T3;
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};

const COMMON: u32 = 0x80042864;
pub const COMMON_MOTIONS: u32 = 0x800D660C;
const SHARED: u32 = 0x80047488;
const REACTIONS: u32 = 0x8003E5B4;
pub mod reactions;

/// Tekken 2's jumps from the stance (up, up-forward, up-back; let go of early they become the low ones 0x6D..=0x6F) and
/// the aliases of Tekken 3's that they stand in for.
const JUMPS: [(i64, &[usize]); 3] = [(0x1EF, &[0x7F, 0x80]), (0x1F1, &[0x81]), (0x1F3, &[0x83, 0x87])];

const THROW_ATTEMPTS: [(u32, i64); 2] = [(0x299, 0x5), (0x29A, 0xA)]; // Tekken 2 slots of the 1+3 / 2+4 throw attempts -> Tekken 3 command
// Tekken 2 property ops -> Tekken 3 (docs/reference/tekken3/move-properties.md §4): 3 effect at a bone, 1 effect at own bone,
// 5 the dust at a bone (Tekken 3's 0x0A, kind 3: P.Jack's flight's jets at his feet, 14 / 17, its only use), 0 (arg 4) the
// impact: the throw's damage is dealt there
fn prop_op(op: u8) -> Option<i64> {
    match op {
        3 => Some(8),
        1 => Some(6),
        5 => Some(0x0A),
        _ => None,
    }
}
pub const EXE: u32 = 0x8000F800; // RAM address - file offset
const ALIAS_BASE: usize = 0x1000; // aliases of the transplanted moves (Tekken 3's table has 4023)
const VICTIM_ALIASES: usize = 0x1400; // + a throw victim's throw_victims entry: its alias, no other set's
const NEUTRAL: i64 = 3; // Tekken 3's neutral alias
const CROUCH: i64 = 0x28; // Tekken 3's crouch
const BACKDASH: usize = 30; // Tekken 3's backdash alias (32 too, from farther off)
const WIN_POSES: [usize; 4] = [0xD67, 0xD68, 0xD69, 0xD6A]; // Tekken 3's win pose aliases

/// Tekken 2 hit mask -> Tekken 3 (level name, level, mask): 0x20 hits standing, 0x10 crouching; the low nibble is the
/// guard that blocks it (1 crouching, 2 standing). No guard = unblockable (P.Jack's Giant Foot Stomp 0x130, Gigaton
/// Punch 0x30), hits standing only = high (ducked), blocked crouching = low, else mid.
fn hit_level(mask: u16) -> (&'static str, i64, i64) {
    if mask & 0x30 != 0 && mask & 0xF == 0 {
        return ("unblockable", 6, 0x607);
    }
    if mask & 0x30 == 0x20 {
        return ("high", 4, 0x412);
    }
    if mask & 0xF == 1 {
        return ("low", 1, 0x10F);
    }
    ("mid", 2, 0x217)
}
const DIRS: [&str; 9] = ["d/b", "d", "d/f", "b", "n", "f", "u/b", "u", "u/f"];
// Tekken 2 conditions (handlers 0x8004E230; a1 the fighter, a2 the opponent) -> Tekken 3's: 0x07 / 0x08 the distance
// at most / at least the parameter = 0x18 / 0x19; 0x0B my attack landed (+0x8B, the mask not the victim's guard's) =
// 0x1A, 0x0C it was blocked (the victim's +0x89) = 0x1B, 0x0D it missed (+0x90, set on its last active frame) = 0x1C;
// 0x19 back turned (+0x28 > 0x4000) = 0x24; 0x27..0x29 the opponent lying (+0x4A bit 0x40), not lying, lying within
// the parameter = 0x35..0x37; 0x2B a counter hit (the victim's +0x95) = 0x39; 0x2A (the opponent lying and my back turned) and 0x2D / 0x2E, 0x35 / 0x36 (the
// timers +0xBA, +0xBC at 0 / running: `timers`) = the engine's own 0x10A and 0x10B..=0x10E. 0x16, 0x1B and 0x34 are
// never true. The others are left out: 0x1E (ducking a high on its way: the donor's movement has it, 0x30), 0x33 (no
// health left: the donor's).
fn cond3(c: u8) -> Option<i64> {
    match c {
        0 => Some(0),
        0x07 => Some(0x18),
        0x08 => Some(0x19),
        0x0B => Some(0x1A),
        0x0C => Some(0x1B),
        0x0D => Some(0x1C),
        0x19 => Some(0x24),
        0x27 => Some(0x35),
        0x28 => Some(0x36),
        0x29 => Some(0x37),
        0x2B => Some(0x39),
        0x2A => Some(0x10A),
        0x2D => Some(0x10B),
        0x2E => Some(0x10C),
        0x35 => Some(0x10D),
        0x36 => Some(0x10E),
        _ => None,
    }
}

/// How a move takes over (an entry's transition, the jump table 0x8004E3D0 of 0x800690A8) -> Tekken 3's (0x80019D40):
/// 0x00 faces the opponent; 0x06 goes on at the next frame, 0x07 with the frame kept (a move's parts share their
/// motion); 0x02, 0x0A, 0x1F start it, the turn of the move left added; 0x0B, 0x0C play it backwards; 0x0E turns to the
/// opponent's side; 0x0F..=0x11 turn round first (the back turned); 0x12, 0x13 are attacks, held to 30 degrees and
/// following the opponent; 0x15, 0x16 turn to him; 0x17..=0x1B, 0x20 go on, 0x18 turned round. The others start it.
fn transition3(tr: u8) -> i64 {
    match tr & 0x7F {
        0x00 => 0,
        0x06 | 0x17 | 0x20 => 2,
        0x07 => 0x11,
        0x0B => 7,
        0x0C => 8,
        0x0E => 0xB,
        0x0F | 0x10 => 0x90,
        0x11 => 0x8E,
        0x12 => 0xC,
        0x13 => 0xE,
        0x14 => 0xF,
        0x15 | 0x16 => 0x10,
        0x18 => 0x82,
        0x19 | 0x1B => 0x14,
        0x1A => 0x15,
        _ => 6,
    }
}

/// The timers a move starts (0x8006A900), in frames, counted down each frame (0x800651F8): its +0x12 bit 0x20 +0xBA
/// (90: the shared kick 0x23F, another one when done again within it), bit 0x40 +0xBC, by character (Michelle 51; King,
/// Armor King and Roger 71: how long the move goes on; the others' stays).
fn timers(t2: &T2Set, r: Mv) -> Result<[i64; 2]> {
    let flags = t2.raw(r).get(0x12).copied().context("a move is short")?;
    Ok(if flags & 0x20 != 0 {
        [90, 0]
    } else if flags & 0x40 != 0 {
        [
            0,
            match t2.ch {
                7 => 51,
                5 | 12 | 22 => 71,
                _ => 0,
            },
        ]
    } else {
        [0, 0]
    })
}
fn arm_bone(b: u8) -> bool {
    (3..11).contains(&b) || b == 0x12 // Tekken 2 bones of the arms (clavicle .. hand), a hand's weapon
}

/// Tekken 2's motion inputs (cmd 0xFFB3..=0xFFF1, the jump table 0x8003DF74): each case loads its sequence's address
/// and calls the matcher 0x80065F60 (Tekken 3's 0x8002CA84): {u16 window, u16 steps (direction | buttons << 8 | any of
/// them << 12) .. 0}.
const MOTIONS: std::ops::RangeInclusive<u16> = 0xFFB3..=0xFFF1;
const MOTION_CASES: u32 = 0x8003DF74;

/// A motion input's window and steps.
fn motion_input(exe: &[u8], cmd: u16) -> Result<(u16, Vec<u16>)> {
    let word = |a: u32| u32at(exe, i64::from(a) - i64::from(EXE));
    let case = word(MOTION_CASES + 4 * u32::from(cmd - MOTIONS.start()))?;
    // lui a1, hi; [the call]; addiu a1, a1, lo
    let (mut hi, mut at) = (None, None);
    for k in 0..8 {
        let op = word(case + 4 * k)?;
        match (op >> 16, hi) {
            (0x3C05, _) => hi = Some(op << 16),
            (0x24A5, Some(h)) => {
                at = Some(h.wrapping_add_signed(i32::from(op as u16 as i16)));
                break;
            }
            _ => {}
        }
    }
    let at = i64::from(at.with_context(|| format!("motion input {cmd:04x} names no sequence"))?) - i64::from(EXE);
    let mut steps = Vec::new();
    for k in 1..32 {
        match u16at(exe, at + 2 * k)? {
            0 => return Ok((u16at(exe, at)?, steps)),
            step => steps.push(step),
        }
    }
    bail!("motion input {cmd:04x} has no end")
}

/// A step as text: f+1+2, 3+4 (neutral), d/f, (1|2) any of them.
fn step_name(w: u16) -> String {
    let b: Vec<String> = (0..4).filter(|b| w >> (8 + b) & 1 != 0).map(|b| (b + 1).to_string()).collect();
    let b = if w & 0x1000 != 0 && b.len() > 1 { format!("({})", b.join("|")) } else { b.join("+") };
    let d = DIRS.get((w as usize & 0xF).wrapping_sub(1)).copied().unwrap_or("*");
    match (d, b.is_empty()) {
        (d, true) => d.into(),
        ("n", _) => b,
        (d, _) => format!("{d}+{b}"),
    }
}

/// Every motion input as shared.json's sequences have them, by Tekken 2's own commands (Tekken 3's are 0xC00E..0xC827).
pub fn sequences(exe: &[u8]) -> Result<Vec<Value>> {
    let step = |w: u16| {
        let buttons: Vec<u16> = (0..4).filter(|b| w >> (8 + b) & 1 != 0).map(|b| b + 1).collect();
        json!({"raw": w, "dir": w & 0xF, "dir_name": DIRS.get((w as usize & 0xF).wrapping_sub(1)).unwrap_or(&"*"),
               "buttons": buttons, "any_of": w & 0x1000 != 0})
    };
    MOTIONS
        .map(|cmd| {
            let (window, steps) = motion_input(exe, cmd)?;
            let names: Vec<String> = steps.iter().map(|&w| step_name(w)).collect();
            Ok(json!({"cmd": cmd, "cmd_hex": format!("0x{cmd:04X}"), "table": "Tekken 2 0x8003DF74", "window": window,
                      "input": names.join(","),
                      "steps": steps.into_iter().map(step).collect::<Vec<_>>()}))
        })
        .collect()
}

fn input_name(cmd: u16) -> String {
    if cmd & 0xC000 != 0 {
        return match cmd {
            0xFFFF => "END".into(),
            0xFFFE => "dash".into(),
            0xFFFD => "backdash".into(),
            _ if MOTIONS.contains(&cmd) => format!("motion {cmd:04x}"),
            _ => format!("special {cmd:04x}"),
        };
    }
    let b: Vec<String> = (0..4).filter(|i| cmd >> i & 1 != 0).map(|i| (i + 1).to_string()).collect();
    let ds: Vec<&str> = (5..14).filter(|k| cmd >> k & 1 != 0).map(|k| DIRS[k - 5]).collect();
    let d = if ds.is_empty() { "*".to_string() } else { ds.join("|") };
    if b.is_empty() { d } else { format!("{d}+{}", b.join("+")) }
}

/// A Tekken 2 move: its own (the record's) or the EXE's common table, and its index.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Mv {
    pub common: bool,
    pub n: u32,
}

impl Mv {
    fn json(&self) -> Value {
        json!([if self.common { "common" } else { "own" }, self.n])
    }
}

/// A command entry: cmd, req, cond, param, dest, transition, window start, end, take-over.
type Ent = (u16, u8, u8, u16, u16, u8, u8, u8, u8);

/// struct.unpack_from's offset: negative counts from the end.
fn pyoff(len: usize, o: i64) -> Result<usize> {
    let o = if o < 0 { o + len as i64 } else { o };
    usize::try_from(o).map_err(|_| anyhow!("an offset before the data"))
}
fn rd<const N: usize>(b: &[u8], o: i64) -> Result<[u8; N]> {
    crate::ps1::bytes::<N>(b, pyoff(b.len(), o)?)
}
fn u16at(b: &[u8], o: i64) -> Result<u16> {
    Ok(u16::from_le_bytes(rd(b, o)?))
}
fn i16at(b: &[u8], o: i64) -> Result<i16> {
    Ok(i16::from_le_bytes(rd(b, o)?))
}
fn u32at(b: &[u8], o: i64) -> Result<u32> {
    Ok(u32::from_le_bytes(rd(b, o)?))
}
fn i32at(b: &[u8], o: i64) -> Result<i32> {
    Ok(i32::from_le_bytes(rd(b, o)?))
}
fn ent_at(b: &[u8], o: i64) -> Result<Ent> {
    let e: [u8; 12] = rd(b, o)?;
    Ok((
        u16::from_le_bytes([e[0], e[1]]),
        e[2],
        e[3],
        u16::from_le_bytes([e[4], e[5]]),
        u16::from_le_bytes([e[6], e[7]]),
        e[8],
        e[9],
        e[10],
        e[11],
    ))
}

/// A move's fields (the order the 'source' entries list them).
#[derive(Clone)]
pub struct Fields {
    pub posture: u16,
    pub mask: u16,
    pub next: i16,
    pub damage: u8,
    pub damage_flags: u8,
    pub frames: u8,
    /// The body's turn at the move's end (65536 a turn), as Tekken 3's in its next-move word: a victim thrown over
    /// lies with its feet away, and the lying move after it faces half a turn on.
    pub turn: u16,
    pub air: bool,
    pub reaction: i16,
    pub active: (u8, u8),
    pub bone: u8,
    pub properties: i32,
}

impl Fields {
    fn source(&self, r: Mv) -> Value {
        json!({"t2": r.json(), "posture": self.posture, "mask": self.mask, "next": self.next, "damage": self.damage,
               "damage_flags": self.damage_flags, "frames": self.frames, "turn": self.turn, "air": self.air,
               "reaction": self.reaction, "active": [self.active.0, self.active.1], "bone": self.bone,
               "properties": self.properties})
    }
}

/// One Tekken 2 character's moves (block +7) with the EXE's common moves and shared lists.
pub struct T2Set<'a> {
    pub d: &'a Disc,
    pub ch: i64,
    pub mv: Vec<u8>,
    h: [i64; 10],
}

impl<'a> T2Set<'a> {
    pub fn new(disc: &'a Disc, block: usize, char_id: i64) -> Result<T2Set<'a>> {
        let mut mv = disc.rec(BLOCK0 + 8 * block + 7)?;
        if mv.get(..4) == Some(b"arc ") {
            let (o, z) = (u32at(mv, 8)? as usize, u32at(mv, 12)? as usize);
            mv = crate::ps1::py_slice(mv, o, o + z);
        }
        let mut h = [
            mv.first().copied().unwrap_or(0) as i64,
            mv.get(1).copied().unwrap_or(0) as i64,
            i16at(mv, 2)? as i64,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
        ];
        for (i, v) in h[3..].iter_mut().enumerate() {
            *v = u32at(mv, 4 + 4 * i as i64)? as i64;
        }
        Ok(T2Set { d: disc, ch: char_id, mv: mv.to_vec(), h })
    }

    pub fn slot(&self, k: i64) -> Result<Option<Mv>> {
        let s = u32at(&self.mv, self.h[3] + 4 * k)?;
        if s == 0xFFFFFFFF {
            return Ok(None);
        }
        Ok(Some(if s & 0x40000000 != 0 { Mv { common: true, n: s & 0xFFFF } } else { Mv { common: false, n: s } }))
    }

    pub fn raw(&self, r: Mv) -> &[u8] {
        let (buf, o) = if r.common {
            (&self.d.exe[..], (COMMON - EXE) as usize + 0x2C * r.n as usize)
        } else {
            (&self.mv[..], self.h[4] as usize + 0x2C * r.n as usize)
        };
        crate::ps1::py_slice(buf, o, o + 0x2C)
    }

    /// The move's motion offset (in the record, or the EXE's common motion area).
    pub fn motion(&self, r: Mv) -> Result<u32> {
        u32at(self.raw(r), 0)
    }

    /// The move's command list, the shared lists it calls expanded (in the order the walker 0x80067AE0 sees).
    pub fn entries(&self, r: Mv) -> Result<Vec<Ent>> {
        #[derive(Clone, Copy, PartialEq)]
        enum Src {
            Own,
            Exe,
            Shared,
        }
        let w2 = u32at(self.raw(r), 8)? as i64;
        let (mut out, mut stack) = (Vec::new(), Vec::new());
        let (mut src, mut e) = (if r.common { Src::Exe } else { Src::Own }, w2);
        let step = |s: Src, e: i64| if s == Src::Exe { e + 12 } else { e + 1 };
        for _ in 0..1_000_000 {
            let ent = match src {
                Src::Own => ent_at(&self.mv, self.h[5] + 12 * e)?,
                Src::Exe => ent_at(&self.d.exe, e - EXE as i64)?,
                Src::Shared => ent_at(&self.d.exe, SHARED as i64 + 12 * e - EXE as i64)?,
            };
            let c = ent.0;
            if c == 0xFFF3 {
                stack.push((src, e));
                (src, e) = (Src::Shared, ent.4 as i64);
                continue;
            }
            if c == 0xFFF2 || (c == 0xFFFF && !stack.is_empty()) {
                (src, e) = stack.pop().context("a shared list returns with nothing to return to")?;
                e = step(src, e);
                continue;
            }
            out.push(ent);
            if c == 0xFFFF {
                return Ok(out);
            }
            e = step(src, e);
        }
        bail!("a command list without its END")
    }

    pub fn fields(&self, r: Mv) -> Result<Fields> {
        let b = self.raw(r);
        let u8at = |o: usize| b.get(o).copied().context("a move is short");
        Ok(Fields {
            posture: u16at(b, 4)?,
            mask: u16at(b, 6)?,
            next: i16at(b, 0xC)?,
            damage: u8at(0xE)?,
            damage_flags: u8at(0xF)?,
            frames: u8at(0x14)?,
            turn: u16at(b, 0x10)?,
            air: u8at(0x13)? == 9,
            reaction: i16at(b, 0x20)?,
            active: (u8at(0x23)?, u8at(0x24)?),
            bone: u8at(0x25)?,
            properties: i32at(b, 0x1C)?,
        })
    }

    /// The move's timed properties (block +7 table at header +0x18, 4-byte {u16 frame, u8 arg, u8 op}, ending with a
    /// zero word; move +0x1C = the first entry's index, -1 none).
    pub fn properties(&self, r: Mv) -> Result<Vec<(u16, u8, u8)>> {
        let i = self.fields(r)?.properties;
        if i < 0 || r.common {
            return Ok(vec![]);
        }
        let mut out = Vec::new();
        let mut o = pyoff(self.mv.len(), self.h[6] + 4 * i as i64)?;
        while o + 4 <= self.mv.len() {
            let (frame, arg, op) = (u16::from_le_bytes([self.mv[o], self.mv[o + 1]]), self.mv[o + 2], self.mv[o + 3]);
            if frame == 0 && arg == 0 && op == 0 {
                break;
            }
            out.push((frame, arg, op));
            o += 4;
        }
        Ok(out)
    }

    /// The move's sound list (move +0x18: own moves an index into the +7 table at header +0x1C, common moves an EXE
    /// address): u16 entries type << 9 | index up to 0xFFFF (player 0x80073174; types 4 / 5 voice the character's
    /// sound index on frame 1).
    pub fn sounds(&self, r: Mv) -> Result<Vec<(u16, u16)>> {
        let o = i32at(self.raw(r), 0x18)?;
        let (buf, mut a) = if r.common {
            let o = o as u32;
            if !(0x80010000..0x80200000).contains(&o) {
                return Ok(vec![]);
            }
            (&self.d.exe[..], (o - EXE) as i64)
        } else {
            if o < 0 {
                return Ok(vec![]);
            }
            (&self.mv[..], self.h[7] + 2 * o as i64)
        };
        let mut out = Vec::new();
        for _ in 0..8 {
            let v = u16at(buf, a)?;
            if v == 0xFFFF {
                break;
            }
            out.push((v >> 9, v & 0x1FF));
            a += 2;
        }
        Ok(out)
    }

    /// Reaction rid (EXE 0x8003E5B4, 18 s16): 7 parameters, then 11 victim slots (for a throw, the last is the
    /// victim's move in the thrower's slot table).
    pub fn reaction_entry(&self, rid: i16) -> Result<[i16; 18]> {
        let mut r = [0; 18];
        for (i, v) in r.iter_mut().enumerate() {
            *v = i16at(&self.d.exe, (REACTIONS - EXE) as i64 + 36 * rid as i64 + 2 * i as i64)?;
        }
        Ok(r)
    }

    pub fn gate(&self, req: u8) -> bool {
        let req = req as i64;
        if req == 0 {
            return true;
        }
        if req < 0x19 {
            return req - 1 == self.ch;
        }
        if req < 0x31 {
            return req - 0x19 != self.ch;
        }
        false // opponent-specific entries: dropped
    }
}

fn dirs_of(cmd: u16) -> Vec<u16> {
    (5..14).filter(|k| cmd >> k & 1 != 0).map(|k| k - 4).collect()
}

/// Tekken 2 entries the transplant follows: a condition Tekken 3 has (`cond3`), this character's, no throws / intros.
fn keep_entry(t2: &T2Set, ent: &Ent) -> bool {
    let (cmd, req, cond) = (ent.0, ent.1, ent.2);
    if cond3(cond).is_none() || !t2.gate(req) {
        return false;
    }
    if cmd & 0xC000 != 0 {
        return matches!(cmd, 0xFFFD..=0xFFFF) || MOTIONS.contains(&cmd);
    }
    // (its run, from farther off: the donor's)
    if cond == 8 && cmd & 0xF == 0 {
        return false;
    }
    let ds = dirs_of(cmd);
    if !ds.is_empty() && ds.iter().all(|d| (7..=9).contains(d)) && cmd & 0xF == 0 {
        return cond == 0 && JUMPS.iter().any(|j| j.0 == ent.4 as i64); // (with the back turned: the donor's)
    }
    if matches!(cmd & 0xF, 0x5 | 0xA) {
        return false; // 1+3 / 2+4: throws (the donor's)
    }
    true
}

/// Tekken 2 moves reachable from `start` through kept entries, and an attack's END and next (+0xC: what it ends in,
/// Lei's turn round after his 3,3), breadth-first.
fn reachable(t2: &T2Set, start: Mv) -> Result<Vec<Mv>> {
    let (mut seen, mut q) = (vec![start], std::collections::VecDeque::from([start]));
    while let Some(r) = q.pop_front() {
        // (an attack's: a walk's or a dash's go on as the donor's movement does; a lying one is Tekken 3's down,
        // `lying_alias`)
        let f = t2.fields(r)?;
        // (or what goes on to another move of the fighter's own: Kazuya's crouch dash; not the walks' slots 0x1AE, 0x1B0)
        let own = !matches!(f.next, 0 | 0x1AE | 0x1B0)
            && (0..0x703).contains(&f.next)
            && t2.slot(f.next as i64)?.is_some_and(|to| !to.common);
        let attack = f.active.0 != 0 || own;
        let mut to = if attack { vec![(f.next as i64, false)] } else { vec![] };
        for ent in t2.entries(r)? {
            if (ent.0 == 0xFFFF && attack) || (ent.0 != 0xFFFF && keep_entry(t2, &ent)) {
                to.push((ent.4 as i64, ent.0 != 0xFFFF));
            }
        }
        // (slots 1 and 3 are the stance, Tekken 3's neutral)
        for (k, command) in to.into_iter().filter(|(k, _)| (0..0x703).contains(k) && !matches!(k, 1 | 3)) {
            if let Some(t) = t2.slot(k)?
                && !seen.contains(&t)
                && (command || lying_alias(t2, k)?.is_none())
            {
                seen.push(t);
                q.push_back(t);
            }
        }
    }
    Ok(seen)
}

/// A lying slot's Tekken 3 down alias (posture 0x40; 0x80 face down): what a move that ends on the floor goes on to
/// (King's missed Frankensteiner), as Tekken 3's own moves do.
fn lying_alias(t2: &T2Set, slot: i64) -> Result<Option<i64>> {
    let Some(r) = t2.slot(slot)? else { return Ok(None) };
    let p = t2.fields(r)?.posture;
    Ok((p & 0x40 != 0).then_some(if p & 0x80 != 0 { 167 } else { 153 }))
}

/// The turn move `r` ends with ([`lying_turn`]).
fn end_turn(t2: &T2Set, r: Mv) -> Result<u16> {
    let f = t2.fields(r)?;
    lying_turn(t2, f.next as i64, f.turn)
}

/// The turn a move ends with, toward the Tekken 3 lying move its lying one (`slot`) gives way to: Tekken 3's lie with the
/// head away from the opponent, as Tekken 2's shared ones; Kuma's own lie the other way round, which is added.
fn lying_turn(t2: &T2Set, slot: i64, turn: u16) -> Result<u16> {
    let Some(r) = t2.slot(slot)? else { return Ok(turn) };
    if lying_alias(t2, slot)?.is_none() {
        return Ok(turn);
    }
    let buf = if r.common { common_motions(t2) } else { &t2.mv[..] };
    let frames = Decoder::new(&t2.d.exe, buf).decode(buf, t2.motion(r)? as usize)?;
    let (rot, _) = clip_tracks(&Trig::new(t2.d)?, frames.get(..1).context("an empty motion")?);
    let [x, y, z, w] = *rot[0].first().context("a motion without its hips")?;
    // (the body's own up, from above)
    let (ux, uz) = (2.0 * (x * y - w * z), 2.0 * (y * z + w * x));
    let quarters = (f64::atan2(ux, -uz) / std::f64::consts::FRAC_PI_2).round() as i64;
    Ok(turn.wrapping_add((quarters.rem_euclid(4) * 0x4000) as u16))
}

/// (stance move, transplanted moves): the attacks and the system moves they pass through.
pub fn graph(t2: &T2Set) -> Result<(Mv, Vec<Mv>)> {
    let stance = t2.slot(3)?.context("the Tekken 2 set has no stance")?;
    let moves = reachable(t2, stance)?.into_iter().filter(|r| *r != stance).collect();
    Ok((stance, moves))
}

/// The common moves whose motions a fighter's set plays: those of [`graph`], and of the throws its attempts, reversals
/// and chains go on to ([`add_throws`]) with their victims'.
pub fn common_moves(t2: &T2Set) -> Result<Vec<Mv>> {
    let (stance, moves) = graph(t2)?;
    let mut out: BTreeSet<Mv> = std::iter::once(stance).chain(moves.iter().copied()).collect();
    let mut throws: Vec<Mv> = Vec::new();
    let attempts = THROW_ATTEMPTS.iter().map(|&(slot, _)| t2.slot(slot as i64)).collect::<Result<Vec<_>>>()?;
    for r in moves.into_iter().chain(attempts.into_iter().flatten()) {
        for from in std::iter::once(r).chain(connect_of(t2, r)?) {
            for e in t2.entries(from)?.into_iter().filter(|e| matches!(e.2, 2 | 3 | 0x3B) && t2.gate(e.1)) {
                throws.extend(t2.slot(e.4 as i64)?);
            }
        }
    }
    let mut seen = BTreeSet::new();
    while let Some(r) = throws.pop() {
        if !seen.insert(r) {
            continue;
        }
        let victim = t2.reaction_entry(t2.fields(r)?.reaction)?[17] as i64;
        let Some(v) = (if victim > 0 { t2.slot(victim)? } else { None }) else { continue };
        out.extend([r, v]);
        out.extend(getting_up(t2, r)?);
        for e in t2.entries(r)?.into_iter().filter(|e| e.0 != 0xFFFF && e.2 == 0 && t2.gate(e.1)) {
            throws.extend(t2.slot(e.4 as i64)?);
        }
    }
    Ok(out.into_iter().filter(|r| r.common).collect())
}

pub fn clip_name(t2: &T2Set, r: Mv, own_motions: &[usize]) -> Result<Option<String>> {
    let o = t2.motion(r)? as usize;
    if r.common {
        return Ok(Some(format!("t2c_{:03}", r.n)));
    }
    Ok(own_motions.iter().position(|m| *m == o).map(|i| format!("t2m_{i:03}")))
}

// ---- building the Tekken 3 set ----------------------------------------------------------------------------------
/// What the build takes from the port's data and the fighter's sound (transplant.rs sets it up).
pub struct Ctx<'a> {
    /// reactions.json entries, common.json moves, shared.json's shared cancels
    pub reactions_t3: Vec<Value>,
    pub common_t3: Vec<Value>,
    pub shared_cancels: Vec<Value>,
    /// common.json's cancels
    pub common_cancels: Vec<Value>,
    /// Tekken 2 voice sound index -> its place in the fighter's category-0 voice row
    pub voice_index: BTreeMap<u16, i64>,
    /// sound.json sfx_table.t2_system.start: Tekken 2 bank-2 sound n is the entry start + n
    pub system_start: i64,
    /// the hit reactions of the Tekken 2 fighters
    pub reactions: &'a reactions::Reactions,
    /// Tekken 2 voice script id -> the port's sound.json script index
    pub script: Option<&'a mut dyn FnMut(u16) -> Result<Option<i64>>>,
}

fn arr(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}
fn int(v: &Value) -> i64 {
    v.as_i64().unwrap_or(0)
}
fn idx(v: &Value, i: i64) -> Result<&Value> {
    usize::try_from(i).ok().and_then(|i| v.get(i)).with_context(|| format!("no entry {i}"))
}
fn obj(v: &mut Value) -> Result<&mut Map<String, Value>> {
    v.as_object_mut().context("a move set entry is not an object")
}
fn list(v: &mut Value) -> Result<&mut Vec<Value>> {
    v.as_array_mut().context("a move set list is not a list")
}
fn zero_active(m: &Value) -> bool {
    m["active"] == json!([0, 0])
}

/// What a donor attack does to a standing victim hit from the front (reaction slot 0): its victim move's clip when
/// that knocks down or launches (a lying or airborne victim move), None for a hit.
fn outcome_t3(ctx: &Ctx, donor: &Value, m: &Value) -> Result<Option<String>> {
    if ctx.reactions_t3.is_empty() {
        return Ok(None);
    }
    let ri = int(&m["reaction"]["index"]);
    let vic = int(&ctx.reactions_t3.get(ri as usize).with_context(|| format!("no reaction {ri}"))?["victims"][0]);
    let aliases = arr(&donor["aliases"]);
    let none = json!({"bank": "none"});
    let r = if (vic as usize) < aliases.len() { &aliases[vic as usize] } else { &none };
    let v = match r["bank"].as_str() {
        Some("own") => Some(idx(&donor["moves"], int(&r["move"]))?),
        Some("common") if !ctx.common_t3.is_empty() => ctx.common_t3.get(int(&r["move"]) as usize),
        _ => None,
    };
    let Some(v) = v else { return Ok(None) };
    let down = int(&v["posture"]["raw"]) & 0x400 != 0 || int(&v["posture"]["base"]) == 4;
    Ok(down.then(|| v["anim"].as_str().unwrap_or("").to_string()))
}

/// The same for a Tekken 2 reaction (0x8003E5B4 slot 7, the front standing victim): posture lying = down, with the
/// highest its root goes in the victim's motion (channel 1, mm: 0x8006234C), None for a hit.
fn outcome_t2(t2: &T2Set, decoders: &mut [Decoder; 2], rid: i16) -> Result<Option<i64>> {
    let Some(v) = t2.slot(t2.reaction_entry(rid)?[7] as i64)? else { return Ok(None) };
    if t2.fields(v)?.posture & 7 != 4 {
        return Ok(None);
    }
    let buf = if v.common { common_motions(t2) } else { &t2.mv[..] };
    let frames = decoders[usize::from(v.common)].decode(buf, t2.motion(v)? as usize)?;
    Ok(Some(frames.iter().map(|c| i64::from(c[1])).max().unwrap_or(0)))
}

/// The EXE's common motions (their offsets are from 0x800D660C).
fn common_motions<'a>(t2: &T2Set<'a>) -> &'a [u8] {
    t2.d.exe.get(off(COMMON_MOTIONS)..).unwrap_or_default()
}

/// A donor attack: (level name, arm, damage, move, knocks down: the highest its victim's root goes, mm).
type Template = (String, bool, i64, usize, Option<i64>);

fn donor_templates(ctx: &Ctx, donor: &Value, world: &mut World) -> Result<Vec<Template>> {
    let mut out = Vec::new();
    for (i, m) in arr(&donor["moves"]).iter().enumerate() {
        let a = &m["attack"];
        let frames = arr(&a["frames"]);
        if int(&m["damage"]) > 0
            && !zero_active(m)
            && a.as_object().is_some_and(|o| !o.is_empty())
            && !frames.is_empty()
            && m["reaction"]["table"] == "reactions"
        {
            let arm = a["bones"].get("end0").map_or(0xC, int) < 0xC;
            let level = m["attack_mask"]["level_name"].as_str().unwrap_or("").to_string();
            // (a clip past its end stays on its last frame: 120 frames hold every victim move)
            let peak = match outcome_t3(ctx, donor, m)? {
                Some(clip) => Some((0..120).try_fold(i64::MIN, |p, f| {
                    world(&clip, f, "root", [0.0; 3]).map(|r| p.max((r[1] * 1000.0).round() as i64))
                })?),
                None => None,
            };
            out.push((level, arm, int(&m["damage"]), i, peak));
        }
    }
    Ok(out)
}

/// The donor attack closest to a Tekken 2 one: same outcome (down / hit), level and limb first; then a hit's
/// damage, a knockdown's height (a fall is no launch).
fn pick_template(templates: &[Template], level: &str, arm: bool, damage: i64, peak: Option<i64>) -> Result<usize> {
    let keeps: [&dyn Fn(&Template) -> bool; 5] = [
        &|t| t.4.is_some() == peak.is_some() && t.0 == level && t.1 == arm,
        &|t| t.4.is_some() == peak.is_some() && t.0 == level,
        &|t| t.4.is_some() == peak.is_some(),
        &|t| t.0 == level,
        &|_| true,
    ];
    let far = |t: &Template| match (t.4, peak) {
        (Some(a), Some(b)) => (a - b).abs(),
        _ => (t.2 - damage).abs(),
    };
    for keep in keeps {
        let mut best: Option<&Template> = None;
        for t in templates.iter().filter(|t| keep(t)) {
            if best.is_none_or(|b| far(t) < far(b)) {
                best = Some(t);
            }
        }
        if let Some(b) = best {
            return Ok(b.3);
        }
    }
    bail!("the donor has no attacks to take a template from")
}

/// world(clip, frame, joint, a point in the joint's frame) -> its glTF position.
pub type World<'w> = dyn FnMut(&str, i64, &str, [f64; 3]) -> Result<[f64; 3]> + 'w;

const BEAM_POINT: u8 = 0x14; // the strike slot of Devil's and Angel's beam (0x8007570C sets its segment)

/// A strike slot's joint and the point in its frame (metres): the bones, then what 0x8006FDEC sets past them: 0x12
/// Yoshimitsu's sword (100, -720, 0) in hand B or Kunimitsu's knife (100, 400, 0) in hand A, 0x13 Roger's tail's end
/// (0x80081FB0: its third link's, 300 long).
fn strike_slot(ch: i64, slot: u8) -> Option<(&'static str, [f64; 3])> {
    match (slot, ch) {
        (0x12, 16) => Some(("hand_A", [0.1, -0.4, 0.0])),
        (0x12, _) => Some(("hand_B", [0.1, 0.72, 0.0])),
        (0x13, _) => Some(("chain0_2", [0.3, 0.0, 0.0])),
        _ => T2_TO_T3.get(slot as usize).map(|&b| (b, [0.0; 3])),
    }
}

/// Strike segments per active frame in Tekken 3's attack space (frame f is pose f - 1; (-x, -y, z) x 1000) of the
/// move's bytes +0x25..+0x28 `[end0, start0, end1, start1]`, as Tekken 3's descriptors have them (0x8006FCB4 and
/// 0x8006FDEC): a start of 0 is the end's place a frame ago, an end1 of 0 leaves one segment, all 0 none (0x8006A8CC).
fn strike_path(world: &mut World, clip: &str, ch: i64, b: [u8; 4], (a0, a1): (u8, u8)) -> Result<Vec<Value>> {
    let mut p = |f: i64, slot: u8| -> Result<[i64; 3]> {
        let (joint, at) = strike_slot(ch, slot).with_context(|| format!("no strike slot {slot:#x}"))?;
        let p = world(clip, f.max(0), joint, at)?;
        Ok([-p[0], -p[1], p[2]].map(|v| (v * 1000.0).round_ties_even() as i64))
    };
    let mut frames = Vec::new();
    for f in a0 as i64..=a1 as i64 {
        let mut segments = Vec::new();
        for (k, &[end, start]) in b.as_chunks::<2>().0.iter().enumerate() {
            if end == 0 && (k == 1 || b[2] == 0) {
                continue;
            }
            segments.push([if start == 0 { p(f - 2, end)? } else { p(f - 1, start)? }, p(f - 1, end)?]);
        }
        frames.push(json!({"frame": f, "segments": segments}));
    }
    Ok(frames)
}

/// The beam's kind of a move (0x8007570C: +0x12 bit 0x10 and a striking slot 0x14, by the slot the move is in): 1
/// slot 0x59C's, 2 0x59D's (Devil's air and ground beams), 3 0x19B's (the win poses').
fn beam_kind(t2: &T2Set, r: Mv) -> Result<Option<i64>> {
    let b = t2.raw(r);
    if b.get(0x12).is_none_or(|f| f & 0x10 == 0) || b.get(0x25..0x29).is_none_or(|s| !s.contains(&BEAM_POINT)) {
        return Ok(None);
    }
    for (k, slot) in [0x59C, 0x59D, 0x19B].into_iter().enumerate() {
        if t2.slot(slot)? == Some(r) {
            return Ok(Some(k as i64 + 1));
        }
    }
    Ok(None)
}

/// The beam attacks' segments (0x80075F68, 0x80076278, 0x80075AAC): from the head 120 back and 130 up (kind 2: 100
/// before it and 160 up), growing 200 a frame along the facing (102, and 110 down), its end kept on the floor.
fn beam_path(world: &mut World, clip: &str, head: u8, kind: i64, (a0, a1): (u8, u8)) -> Result<Vec<Value>> {
    let bone = T2_TO_T3.get(head as usize).copied().unwrap_or("head");
    let (back, high, along, down) = if kind == 1 { (120, 130, 200, 0) } else { (-100, 160, 102, 110) };
    let mut frames = Vec::new();
    for f in a0 as i64..=a1 as i64 {
        let p = world(clip, f - 1, bone, [0.0; 3])?;
        let [x, y, z] = [-p[0], -p[1], p[2]].map(|v| (v * 1000.0).round_ties_even() as i64);
        let (y, z, k) = (y - high, z - back, f - a0 as i64);
        frames.push(json!({"frame": f, "segments": [[[x, y, z], [x, (y + down * k).min(0), z + along * k]]]}));
    }
    Ok(frames)
}

fn end_entry(dest: i64, ws: u8, we: u8, tk: u8, transition: i64) -> Value {
    json!({"cmd": 0xC000, "kind": "end", "input": "END", "req": 0, "cond": 0, "param": 0, "dest": dest,
           "win_start": ws, "win_end": we, "exec": tk, "transition": transition})
}

/// The Tekken 3 set: the donor's, its stance list re-made with the Tekken 2 commands first. world_of(clip, frame,
/// t3 bone name) -> glTF position of a joint (the transplanted glb). Also the transplanted moves.
pub fn build(
    ctx: &mut Ctx,
    t2: &T2Set,
    donor: &Value,
    motions_of_record: &[usize],
    world_of: &mut World,
    moveset_id: i64,
    throw_victims: &mut Vec<Value>,
) -> Result<(Value, Vec<Mv>)> {
    let mut out = donor.clone();
    let o = obj(&mut out)?;
    o.insert("moveset_id".into(), json!(moveset_id));
    o.insert("source_records".into(), json!([format!("Tekken 2 block +7 (character {})", t2.ch)]));
    for k in ["md5", "size", "raw_hex"] {
        o.shift_remove(k);
    }
    let (stance, moves) = graph(t2)?;
    let own_motions = motions_of_record;
    let alias_of: HashMap<Mv, i64> = moves.iter().enumerate().map(|(i, r)| (*r, (ALIAS_BASE + i) as i64)).collect();
    {
        let aliases = list(&mut out["aliases"])?;
        let need = (ALIAS_BASE + moves.len()).saturating_sub(aliases.len());
        aliases.extend((0..need).map(|_| json!({"bank": "none", "move": null})));
    }
    let templates = donor_templates(ctx, donor, world_of)?;
    let mut decoders = [Decoder::new(&t2.d.exe, &t2.mv), Decoder::new(&t2.d.exe, common_motions(t2))];
    let tpl_moves = arr(&donor["moves"]);
    let mut cancels: Vec<Value> = arr(&out["cancels"]).to_vec();

    let dest_alias = |slot: i64| -> Result<Option<i64>> {
        if slot == 1 || slot == 3 {
            return Ok(Some(NEUTRAL));
        }
        // (a jump's landing with down held)
        if slot == 0x57 {
            return Ok(Some(CROUCH));
        }
        let r = if slot < 0x703 { t2.slot(slot)? } else { None };
        if r == Some(stance) {
            return Ok(Some(NEUTRAL));
        }
        match r.and_then(|r| alias_of.get(&r).copied()) {
            Some(a) => Ok(Some(a)),
            None if r.is_some() => lying_alias(t2, slot),
            None => Ok(None),
        }
    };

    // The move's Tekken 2 entries as Tekken 3 entries (kept ones whose destination exists), END last. In the
    // stance's list only the attacks, the dashes and f (the Mishima step chain) are taken: the donor's movement
    // (walking back guards in Tekken 3) stays.
    let convert_list = |r: Mv, stance_list: bool| -> Result<Vec<Value>> {
        let mut lst: Vec<Value> = Vec::new();
        for ent in t2.entries(r)? {
            let (cmd, _req, cond, param, dest, tr, ws, we, tk) = ent;
            if cmd == 0xFFFF {
                let a = dest_alias(dest as i64)?;
                lst.push(end_entry(a.unwrap_or(NEUTRAL), ws, we, tk, transition3(tr)));
                break;
            }
            if !keep_entry(t2, &ent) {
                continue;
            }
            if stance_list
                && !(cmd & 0xF != 0 || MOTIONS.contains(&cmd) || cmd == 0xFFFE || cmd == 0xFFFD || cmd == 0x410)
                && !JUMPS.iter().any(|j| j.0 == dest as i64)
            {
                continue;
            }
            let Some(a) = dest_alias(dest as i64)? else {
                continue;
            };
            let (kind, c3) = match cmd {
                0xFFFE => ("dash", 0xC001),
                0xFFFD => ("backdash", 0xC002),
                _ if MOTIONS.contains(&cmd) => ("sequence", cmd as i64),
                _ => ("command", cmd as i64),
            };
            // walks and dashes track the opponent as Tekken 3's do (0x18, mode 8: they turn to face him)
            let t = transition3(tr);
            let walk = cond == 0
                && matches!(cmd, 0x410 | 0x110 | 0xFFFE | 0xFFFD)
                && !matches!(t, 2 | 0x11)
                && t2.slot(dest as i64)?.map(|to| t2.fields(to)).transpose()?.is_none_or(|f| f.active.0 == 0);
            let t = if walk { 0x18 } else { t };
            lst.push(
                json!({"cmd": c3, "kind": kind, "input": input_name(cmd), "req": 0, "cond": cond3(cond).unwrap_or(0),
                            "param": param, "dest": a, "win_start": ws, "win_end": we, "exec": tk,
                            "transition": t}),
            );
        }
        if lst.last().is_none_or(|e| e["kind"] != "end") {
            lst.push(end_entry(NEUTRAL, 0, 0, 0, 6));
        }
        Ok(lst)
    };

    // the transplanted moves
    for &r in &moves {
        let f = t2.fields(r)?;
        let clip = clip_name(t2, r, own_motions)?;
        let nframes = motion_frames(t2, r)?; // +0x14 (the homing / landing frame) is kept in 'source'
        let (a0, a1) = f.active;
        let level = if a0 != 0 { hit_level(f.mask) } else { ("none", 0, 0) };
        let arm = arm_bone(f.bone);
        let n_moves = arr(&out["moves"]).len();
        // (slot 0: none, an entry takes over before the end, the one without an input or the END's)
        let slot = if f.next != 0 {
            f.next as i64
        } else {
            let own = t2.entries(r)?;
            own.iter().find(|e| e.0 == 0xFFFF || e.0 == 0x10 && e.2 == 0 && t2.gate(e.1)).map_or(0, |e| e.4 as i64)
        };
        let next = dest_alias(slot)?.filter(|a| *a != 0).unwrap_or(NEUTRAL);
        let mut mv = json!({"index": n_moves, "anim": clip, "frames": nframes, "motion_tag": n_moves,
                            "next": {"alias": next, "hi": if (0x1000..0x1400).contains(&next) { f.turn } else { lying_turn(t2, slot, f.turn)? }}, "damage": if a0 != 0 { f.damage } else { 0 },
                            "damage_type": 0, "air_drift": 0, "active": if a0 != 0 { [a0, a1] } else { [0, 0] }, "hitstop": 0,
                            "reaction": {"index": 0, "table": "reactions"}, "close_range": 0,
                            "flags24": {"raw": 0x70000000, "camera_script": 0}, "bytes_18": {}, "timers": timers(t2, r)?, "source": f.source(r)});
        // its time in the air and its way along there (+0x13..+0x17), as Tekken 3's
        let air: [u8; 5] = t2.raw(r).get(0x13..0x18).context("a short move")?.try_into()?;
        if air[0] != 0 {
            mv["bytes_18"] = json!({"jump_start": air[0], "jump_end": air[1], "hold_frame": air[2]});
            mv["air_drift"] = json!(i16::from_le_bytes([air[3], air[4]]));
        }
        let base = f.posture & 7;
        mv["posture"] = if air[0] != 0 && base == 0 {
            // (jumping forward 0x100, back 0x200)
            json!({"raw": 0x842 | i64::from(f.posture & 0x300) << 8, "base": 2})
        } else if f.posture & 0x08 != 0 {
            if base == 1 { json!({"raw": 0x3129, "base": 1}) } else { json!({"raw": 0x1052, "base": 2}) }
        } else if base == 1 {
            json!({"raw": 0x2021, "base": 1})
        } else {
            json!({"raw": 0x842, "base": 2})
        };
        mv["attack_mask"] = json!({"raw": level.2, "mask": level.2, "level": level.1, "level_name": level.0});
        if a0 != 0 {
            let ti =
                pick_template(&templates, level.0, arm, f.damage as i64, outcome_t2(t2, &mut decoders, f.reaction)?)?;
            let t = &tpl_moves[ti];
            for k in ["reaction", "close_range", "hitstop", "push_control", "flags24", "sounds", "sound_list", "desc0"]
            {
                if let Some(x) = t.get(k) {
                    mv[k] = x.clone();
                }
            }
            // (its own reaction; Tekken 2 has none for a hit from close by)
            let ri = ctx.reactions.index(f.reaction).context("an attack without its reaction")?;
            (mv["reaction"], mv["close_range"]) = (json!({"index": ri, "table": "reactions"}), json!(0));
            let clip = clip.clone().context("an attack without its clip")?;
            let b: [u8; 4] = t2.raw(r).get(0x25..0x29).context("a short move")?.try_into()?;
            let frames = match beam_kind(t2, r)? {
                Some(kind) => beam_path(world_of, &clip, b[0], kind, f.active)?,
                None => strike_path(world_of, &clip, t2.ch, b, f.active)?,
            };
            mv["attack"] = json!({"header_bytes": b, "frames": frames,
                                  "bones": {"end0": b[0], "start0": b[1], "end1": b[2], "start1": b[3]}});
            mv["template"] = t["index"].clone();
        }
        // the sounds: the Tekken 2 move's own swing, hit and voices instead of the donor's
        let mut sounds: Vec<Value> =
            arr(&mv["sounds"]).iter().filter(|e| ![1, 2, 6, 7, 8, 9, 10].contains(&int(&e["type"]))).cloned().collect();
        sounds.extend(hit_entries(ctx, t2, r)?);
        sounds.extend(voice_entries(ctx, t2, r, f.damage as i64)?);
        mv["sounds"] = json!(sounds);
        let mi = mv["index"].clone();
        list(&mut out["moves"])?.push(mv);
        out["aliases"][alias_of[&r] as usize] = json!({"bank": "own", "move": mi});
    }
    // the donor's stance list without the donor's own attacks (its shared lists inlined so they can be filtered);
    // throws and everything that is not an attack stay
    let neutral_move = int(&donor["aliases"][NEUTRAL as usize]["move"]) as usize;
    let st = idx(&donor["moves"], neutral_move as i64)?;
    let t2_first: Vec<Value> = convert_list(stance, true)?.into_iter().filter(|e| e["kind"] != "end").collect();
    // (the full crouch: where the stance's d goes at its END)
    let mut crouch = None;
    for (cmd, _, cond, _, dest, ..) in t2.entries(stance)? {
        if cmd & !0x10 == 0x40
            && cond == 0
            && let Some(down) = t2.slot(dest as i64)?
        {
            let end = t2.entries(down)?.into_iter().find(|e| e.0 == 0xFFFF);
            crouch = end.map(|e| t2.slot(e.4 as i64)).transpose()?.flatten();
            break;
        }
    }
    let t2_lists = [t2_first.clone(), crouch.map(|c| convert_list(c, false)).transpose()?.unwrap_or_default()];
    let mut kept: Vec<&Value> = Vec::new();
    let mut end = None;
    for e in arr(&donor["cancels"]).iter().skip(int(&st["cancel_start"]) as usize) {
        if e["kind"] == "call" {
            let sub = ctx
                .shared_cancels
                .iter()
                .skip(int(&e["dest"]) as usize)
                .take_while(|s| s["kind"] != "return" && s["kind"] != "end");
            kept.extend(sub.filter(|x| !donor_attack(donor, x)));
            continue;
        }
        if e["kind"] == "end" {
            end = Some(e);
            break;
        }
        if !donor_attack(donor, e) {
            kept.push(e);
        }
    }
    let end = end.context("the donor's stance list has no END")?;
    let kept: Vec<Value> = kept.into_iter().cloned().collect();
    // the motion inputs come first, as in Tekken 2's lists, then the throws (else 1+3 would match the 1 entries)
    let is_motion = |x: &Value| x["kind"] == "sequence";
    let is_throw = |x: &&Value| x["kind"] == "command" && matches!(int(&x["cmd"]) & 0xF, 0x5 | 0xA);
    // the walks the stance takes from Tekken 2 (f, the dashes) are stood in like the stance: motions, the donor's throws
    // first, then their other Tekken 2 entries without the plain back / down ones, then the donor's movement (walking
    // back guards, up sidesteps or jumps, down crouches: Tekken 2's walk lists have none of it)
    let (mut walks, mut backdashes) = (Vec::new(), Vec::new());
    for (cmd, _, _, _, dest, ..) in t2.entries(stance)? {
        if matches!(cmd, 0x410 | 0xFFFE | 0xFFFD)
            && let Some(to) = t2.slot(dest as i64)?
            && to != stance
            && t2.fields(to)?.active.0 == 0
        {
            walks.push(to);
            if cmd == 0xFFFD {
                backdashes.push(to);
            }
        }
    }
    let t2_moves = ["f", "dash", "backdash"];
    // the dashes (where a kept f,f leads) run as the donor's: its dash's entries into the run (f held on at its frame
    // 12, or let go far off), the Ultimate Tackle's way in (Tekken 2's own run is behind a distance condition, 0x08)
    let mut dashes = Vec::new();
    for &r in std::iter::once(&stance).chain(&moves) {
        for ent in t2.entries(r)? {
            if ent.0 == 0xFFFE
                && keep_entry(t2, &ent)
                && let Some(to) = t2.slot(ent.4 as i64)?
                && moves.contains(&to)
                && !dashes.contains(&to)
            {
                dashes.push(to);
            }
        }
    }
    let donor_list = |alias: i64| -> Vec<Value> {
        let Some(m) = donor["aliases"].get(alias as usize).filter(|a| a["bank"] == "own") else { return vec![] };
        let start = int(&donor["moves"][int(&m["move"]) as usize]["cancel_start"]) as usize;
        arr(&donor["cancels"]).iter().skip(start).take_while(|e| e["kind"] != "end").cloned().collect()
    };
    let donor_dash = kept
        .iter()
        .find(|x| x["kind"] == "dash" && int(&x["cond"]) == 0)
        .map_or(vec![], |x| donor_list(int(&x["dest"])));
    let run_alias =
        donor_dash.iter().find(|e| int(&e["cmd"]) == 0x410 && int(&e["cond"]) == 0).map(|e| e["dest"].clone());
    let run: Vec<Value> = donor_dash
        .into_iter()
        .filter(|e| e["kind"] == "command" && int(&e["cmd"]) & 0xF == 0 && Some(&e["dest"]) == run_alias.as_ref())
        .collect();
    let mut sidesteps = Vec::new();
    for e in donor_list(JUMPS[0].1[0] as i64) {
        let sub = ctx.shared_cancels.iter().skip(int(&e["dest"]) as usize).take_while(|s| s["kind"] != "return");
        let each: Vec<Value> = if e["kind"] == "call" { sub.cloned().collect() } else { vec![e] };
        sidesteps.extend(
            each.into_iter().filter(|e| e["kind"] == "command" && int(&e["cmd"]) & 0xF == 0 && int(&e["win_end"]) <= 8),
        );
    }
    // command lists of the transplanted moves
    for &r in &moves {
        let m = int(&out["aliases"][alias_of[&r] as usize]["move"]) as usize;
        out["moves"][m]["cancel_start"] = json!(cancels.len());
        let lst = convert_list(r, false)?;
        // (up let go of at once is Tekken 3's sidestep, not in Tekken 2: the donor's jump's entries without a button
        // go after the jump's own attacks)
        if Some(r) == t2.slot(JUMPS[0].0)? {
            let (buttons, rest): (Vec<Value>, Vec<Value>) =
                lst.into_iter().partition(|e| int(&e["cmd"]) & 0xC00F != 0 && e["kind"] != "end");
            cancels.extend(buttons);
            cancels.extend(sidesteps.iter().cloned());
            cancels.extend(rest);
            continue;
        }
        let run = if dashes.contains(&r) { run.as_slice() } else { &[] };
        if !walks.contains(&r) {
            cancels.extend(run.iter().cloned());
            cancels.extend(lst);
            continue;
        }
        let back_down = |e: &Value| int(&e["cmd"]) & 0xC00F == 0 && int(&e["cmd"]) & 0x4F << 5 != 0;
        let (own, end) = lst.split_at(lst.len() - 1);
        // (a backdash goes on with back held, as Tekken 3's: the donor's walk back is left out of it)
        let back = backdashes.contains(&r).then_some("b");
        cancels.extend(own.iter().filter(|e| is_motion(e)).cloned());
        cancels.extend(kept.iter().filter(|x| is_throw(x)).map(|x| (*x).clone()));
        cancels.extend(run.iter().cloned());
        cancels.extend(own.iter().filter(|e| !is_motion(e) && !back_down(e)).cloned());
        cancels.extend(
            kept.iter()
                .filter(|x| {
                    let input = x["input"].as_str().unwrap_or("");
                    !is_throw(x) && !t2_moves.contains(&input) && Some(input) != back
                })
                .map(|x| (*x).clone()),
        );
        cancels.extend(end.iter().cloned());
    }
    // what goes into a jump of Tekken 3's goes into Tekken 2's
    for (slot, aliases) in JUMPS {
        if let Some(a) = t2.slot(slot)?.and_then(|r| alias_of.get(&r)) {
            for &k in aliases {
                out["aliases"][k] = out["aliases"][*a as usize].clone();
            }
        }
    }
    // throws: the donor's 1+3 / 2+4 attempts (their motion and timing), connecting to the Tekken 2 throws
    add_throws(ctx, t2, donor, &mut out, &mut cancels, own_motions, throw_victims, &moves)?;
    let reactions = ctx.reactions;
    reactions.add(ctx, t2, &mut out, &mut cancels, own_motions)?;
    // the stance: the Tekken 2 commands first, then the donor's list
    out["moves"][neutral_move]["cancel_start"] = json!(cancels.len());
    let (motions, t2_first): (Vec<Value>, Vec<Value>) = t2_first.into_iter().partition(is_motion);
    cancels.extend(motions);
    cancels.extend(kept.iter().filter(|x| is_throw(x)).map(|x| (*x).clone()));
    cancels.extend(t2_first);
    cancels.extend(kept.iter().filter(|x| !is_throw(x)).map(|x| (*x).clone()));
    cancels.push(end.clone());
    out["moves"][neutral_move]["anim"] = json!(clip_name(t2, stance, own_motions)?);
    out["moves"][neutral_move]["frames"] = json!(motion_frames(t2, stance)?);
    // Tekken 2 has no intros: a round starts in the stance (slot 0, the round's first move, is the stance's motion)
    for a in 0..3 {
        out["aliases"][a] = out["aliases"][NEUTRAL as usize].clone();
    }
    // the win poses: slots 0x19B..0x19E, picked by a held □ △ × ○ (0x8006752C) as Tekken 3's 0xD67..0xD6A
    for (k, alias) in WIN_POSES.into_iter().enumerate() {
        let Some(r) = t2.slot(0x19B + k as i64)? else { continue };
        let Some(clip) = clip_name(t2, r, own_motions)?.filter(|_| out["aliases"][alias]["bank"] == "own") else {
            continue;
        };
        let m = int(&out["aliases"][alias]["move"]) as usize;
        let sounds = voice_entries(ctx, t2, r, 0)?;
        let properties = t3_properties(t2, r, 0)?;
        let mv = obj(&mut out["moves"][m])?;
        mv.insert("anim".into(), json!(clip));
        mv.insert("frames".into(), json!(motion_frames(t2, r)?));
        if let Some(next) = mv.get_mut("next") {
            next["hi"] = json!(end_turn(t2, r)?);
        }
        mv.insert("sounds".into(), json!(sounds));
        mv.shift_remove("property_list");
        // (its own timed properties: P.Jack's flight's dust)
        mv.insert("properties".into(), json!(properties));
    }
    // the Tekken 2 backdash is the fighter's backdash, Tekken 3's alias: what the system reads by it (Tekken Ball's
    // back-step push, 0x800B068C) sees it
    if let Some(&b) = backdashes.first() {
        out["aliases"][BACKDASH] = out["aliases"][alias_of[&b] as usize].clone();
        for c in cancels.iter_mut().filter(|c| c["kind"] == "backdash" && c["dest"] == json!(alias_of[&b])) {
            c["dest"] = json!(BACKDASH);
        }
    }
    donor_moves_off(ctx, donor, &mut out, &mut cancels, neutral_move, throw_victims, &t2_lists)?;
    motions_on_the_way(ctx, &mut out, &mut cancels)?;
    for (i, c) in cancels.iter_mut().enumerate() {
        obj(c)?.insert("index".into(), json!(i));
    }
    out["cancels"] = json!(cancels);
    Ok((out, moves))
}

/// The moves that fire the beam from the head (0x8007570C, [`beam_kind`]: Devil's and Angel's two attacks and win
/// poses): [move of `set`, first and last active frame, kind] each. `moves`: the transplanted ones, as [`build`]
/// returned them.
pub fn beam(t2: &T2Set, set: &Value, moves: &[Mv]) -> Result<Vec<Value>> {
    let mut out = Vec::new();
    let mut add = |alias: usize, r: Mv| -> Result<()> {
        let a = &set["aliases"][alias];
        if let Some(kind) = beam_kind(t2, r)?.filter(|_| a["bank"] == "own") {
            let (a0, a1) = t2.fields(r)?.active;
            out.push(json!([a["move"], a0, a1, kind]));
        }
        Ok(())
    };
    for (i, &r) in moves.iter().enumerate() {
        add(ALIAS_BASE + i, r)?;
    }
    for (k, alias) in WIN_POSES.into_iter().enumerate() {
        if let Some(r) = t2.slot(0x19B + k as i64)? {
            add(alias, r)?;
        }
    }
    Ok(out)
}

/// No move of the donor's own stays (#302): an alias a button enters (the set's lists, common.json's, the shared
/// ones) for a donor move playing one of its own motions (attacks, taunts, stances, chain throws) or one going on into
/// those without a button is off, and so is a throw's link into one of the donor's own throws: the engine takes no
/// command into it and borrows nothing. An off alias becomes the Tekken 2 move its inputs play: each direction and
/// buttons reaching it first in a list still played (the set's, the common and shared ones) votes for what Tekken 2's
/// stance (`t2_lists[0]`) or, from a crouch, its full crouch (`[1]`) plays for them; so standing up out of a crouch
/// f+1 is Tekken 2's f+1. The set's own entries into one go where their own votes do (else to the stance's move of the
/// same command; a crouching move gets its shared lists inlined for that): a full crouch's d+2 is its d/b|d+2. The
/// common clips' moves, movement (a run's tackle), guard, reactions, getting up and the throw victims stay.
fn donor_moves_off(
    ctx: &Ctx,
    donor: &Value,
    out: &mut Value,
    cancels: &mut Vec<Value>,
    neutral_move: usize,
    throw_victims: &[Value],
    t2_lists: &[Vec<Value>; 2],
) -> Result<()> {
    let n_donor = arr(&donor["moves"]).len();
    let victims: BTreeSet<i64> = ctx
        .reactions_t3
        .iter()
        .flat_map(|e| arr(&e["victims"]).iter().map(int))
        .chain(throw_victims.iter().map(int))
        // (and where the common moves go on by themselves: getting up's kicks)
        .chain(ctx.common_t3.iter().map(|m| int(&m["next"]["alias"])))
        .chain(ctx.common_cancels.iter().filter(|e| e["kind"] == "end").map(|e| int(&e["dest"])))
        .collect();
    let command = |e: &Value| e["kind"] == "command" || e["kind"] == "sequence";
    let button = |e: &Value| e["kind"] == "sequence" || int(&e["cmd"]) & 0xC000 == 0 && int(&e["cmd"]) & 0xF != 0;
    let donor_move = |a: i64| -> Option<usize> {
        let r = usize::try_from(a).ok().and_then(|a| out["aliases"].get(a)).filter(|r| r["bank"] == "own")?;
        let m = r["move"].as_u64()? as usize;
        (m < n_donor && m != neutral_move && !victims.contains(&a)).then_some(m)
    };
    // the donor's own moves: its own motions (its attacks, taunts, stances, throws; the common clips' moves, a crouch's
    // jab, the jumps' and getting up's kicks, are every Tekken 3 fighter's and stay), and what goes on into one without
    // a button (its next, END, a string's next part)
    let moves = arr(&out["moves"]);
    let mut own: BTreeSet<usize> =
        (0..n_donor).filter(|&m| moves[m]["anim"].as_str().is_some_and(|s| s.starts_with("motion_"))).collect();
    loop {
        let n = own.len();
        for m in (0..n_donor).filter(|m| !own.contains(m)).collect::<Vec<_>>() {
            let into = |a: i64| donor_move(a).is_some_and(|d| own.contains(&d));
            let mut leads = into(int(&moves[m]["next"]["alias"]));
            if let Some(start) = moves[m]["cancel_start"].as_u64() {
                let mut list: Vec<&Value> = Vec::new();
                for e in cancels.iter().skip(start as usize) {
                    if e["kind"] == "call" {
                        let sub = ctx.shared_cancels.iter().skip(int(&e["dest"]) as usize);
                        list.extend(sub.take_while(|s| s["kind"] != "return" && s["kind"] != "end"));
                        continue;
                    }
                    list.push(e);
                    if e["kind"] == "end" {
                        break;
                    }
                }
                leads |= list.iter().any(|e| (e["kind"] == "end" || command(e) && !button(e)) && into(int(&e["dest"])));
            }
            if leads {
                own.insert(m);
            }
        }
        if own.len() == n {
            break;
        }
    }
    // (a throw's link, 0x21, into the donor's own throw: the sides and the back Tekken 2 has no throw for)
    let link = |e: &Value, m: usize| {
        int(&e["transition"]) & 0x7F == 0x21 && moves[m]["anim"].as_str().is_some_and(|s| s.starts_with("motion_"))
    };
    let mut off = BTreeSet::new();
    for e in cancels.iter().chain(&ctx.common_cancels).chain(&ctx.shared_cancels).filter(|e| command(e)) {
        let a = int(&e["dest"]);
        if donor_move(a).is_some_and(|m| own.contains(&m) && (button(e) || link(e, m))) {
            off.insert(a);
        }
    }
    // the Tekken 2 stance's own commands (its moves and the throws made for it): cmd -> alias
    let start = int(&out["moves"][neutral_move]["cancel_start"]) as usize;
    let mut stance = BTreeMap::new();
    for e in cancels
        .iter()
        .skip(start)
        .take_while(|e| e["kind"] != "end")
        .filter(|e| e["kind"] == "command" && int(&e["req"]) == 0 && int(&e["cond"]) == 0)
        .filter(|e| out["aliases"][int(&e["dest"]) as usize]["move"].as_u64().is_some_and(|m| m as usize >= n_donor))
    {
        stance.entry(int(&e["cmd"])).or_insert(int(&e["dest"]));
    }
    // the votes (lying states have none: Tekken 2's ground moves are not taken)
    let t2_cells = t2_lists.each_ref().map(|l| first_cells(l, 0, &[]));
    let t2_answer = |crouching: bool, d: i64, b: i64| {
        // (0x10B, a kick not just done, is the first of u/b+4's two)
        let mut cells = t2_cells[usize::from(crouching)].iter();
        let cell = cells.find(|c| c.1 == d && c.2 == b && matches!(int(&c.0["cond"]), 0 | 0x10B));
        cell.map(|c| int(&c.0["dest"])).filter(|&a| a != NEUTRAL)
    };
    let played: BTreeSet<i64> = arr(&out["aliases"])
        .iter()
        .enumerate()
        .filter(|(a, r)| r["bank"] == "own" && !off.contains(&(*a as i64)))
        .map(|(_, r)| int(&r["move"]))
        .collect();
    let cells = |list, start| first_cells(list, start, &ctx.shared_cancels);
    let set_lists =
        moves.iter().enumerate().filter(|(m, _)| played.contains(&(*m as i64))).map(|(_, m)| (m, cancels.as_slice()));
    // (by alias, and by the set's own entry: a crouch's d+2 is the full crouch's, a standing one the stance's)
    let index: HashMap<usize, usize> =
        cancels.iter().enumerate().map(|(i, e)| (e as *const Value as usize, i)).collect();
    let (mut votes, mut entry_votes) = (BTreeMap::new(), BTreeMap::new());
    for (m, list) in set_lists.chain(ctx.common_t3.iter().map(|m| (m, ctx.common_cancels.as_slice()))) {
        let (Some(start), base) = (m["cancel_start"].as_u64(), int(&m["posture"]["base"])) else { continue };
        for (e, d, b) in cells(list, start as usize) {
            let a = int(&e["dest"]);
            if base == 4 || !off.contains(&a) || int(&e["transition"]) & 0x7F == 0x21 {
                continue;
            }
            if let Some(t2) = t2_answer(base == 1, d, b) {
                *votes.entry(a).or_insert_with(BTreeMap::new).entry(t2).or_insert(0) += 1;
                if let Some(&i) = index.get(&(e as *const Value as usize)) {
                    *entry_votes.entry(i).or_insert_with(BTreeMap::new).entry(t2).or_insert(0) += 1;
                }
            }
        }
    }
    let most = |v: &BTreeMap<i64, usize>| v.iter().max_by_key(|&(t2, n)| (*n, std::cmp::Reverse(*t2))).map(|x| *x.0);
    // a donor's own copy of a lying common move (the only one of its clip and next) whose list goes into an off alias
    // (Lei's: his own ground moves) is the common move, the system's list
    let mut lying = BTreeMap::new();
    for (m, mv) in moves.iter().enumerate().filter(|(_, mv)| int(&mv["posture"]["base"]) == 4) {
        let copy = |c: &Value| c["anim"] == mv["anim"] && c["next"]["alias"] == mv["next"]["alias"];
        let mut same = ctx.common_t3.iter().enumerate().filter(|(_, c)| copy(c)).map(|(c, _)| c);
        let common = same.next().filter(|_| same.next().is_none());
        if let (Some(c), Some(start)) = (common, mv["cancel_start"].as_u64())
            && played.contains(&(m as i64))
            && cells(cancels, start as usize).iter().any(|e| off.contains(&int(&e.0["dest"])))
        {
            lying.insert(m as u64, c);
        }
    }
    // a crouching move of the set whose lists go into an off alias where Tekken 2's full crouch plays another move than
    // the alias becomes gets a list of its own, the shared ones inlined, going to the full crouch's (a full crouch's d+2
    // is its d/b|d+2, the stance's d+2 another move)
    let mut crouching = Vec::new();
    for (m, mv) in
        moves.iter().enumerate().filter(|(m, mv)| played.contains(&(*m as i64)) && mv["posture"]["base"] == 1)
    {
        let Some(start) = mv["cancel_start"].as_u64() else { continue };
        let mut lst: Vec<Value> = Vec::new();
        for e in cancels.iter().skip(start as usize) {
            if e["kind"] == "call" {
                let s = ctx.shared_cancels.iter().skip(int(&e["dest"]) as usize);
                lst.extend(s.take_while(|s| s["kind"] != "return" && s["kind"] != "end").cloned());
                continue;
            }
            lst.push(e.clone());
            if e["kind"] == "end" {
                break;
            }
        }
        let at: HashMap<usize, usize> = lst.iter().enumerate().map(|(i, e)| (e as *const Value as usize, i)).collect();
        let mut own_votes = BTreeMap::new();
        for (e, d, b) in first_cells(&lst, 0, &[]) {
            let a = int(&e["dest"]);
            if let (true, Some(t2), Some(&i)) = (
                off.contains(&a) && int(&e["transition"]) & 0x7F != 0x21,
                t2_answer(true, d, b),
                at.get(&(e as *const Value as usize)),
            ) {
                *own_votes.entry(i).or_insert_with(BTreeMap::new).entry(t2).or_insert(0) += 1;
            }
        }
        let new: Vec<(usize, i64)> = own_votes
            .iter()
            .filter_map(|(&i, v)| most(v).map(|t2| (i, t2)))
            .filter(|&(i, t2)| votes.get(&int(&lst[i]["dest"])).and_then(most) != Some(t2))
            .collect();
        if !new.is_empty() {
            for (i, t2) in new {
                lst[i]["dest"] = json!(t2);
            }
            crouching.push((m, lst));
        }
    }
    for (i, e) in cancels.iter_mut().enumerate().filter(|(_, e)| command(e) && off.contains(&int(&e["dest"]))) {
        if let Some(t2) = entry_votes.get(&i).and_then(most).or_else(|| stance.get(&int(&e["cmd"])).copied()) {
            e["dest"] = json!(t2);
        }
    }
    for (m, lst) in crouching {
        out["moves"][m]["cancel_start"] = json!(cancels.len());
        cancels.extend(lst);
    }
    for a in off {
        out["aliases"][a as usize] = match votes.get(&a).and_then(most) {
            Some(t2) => out["aliases"][t2 as usize].clone(),
            None => json!({"bank": "off", "move": null}),
        };
    }
    for r in list(&mut out["aliases"])?.iter_mut().filter(|r| r["bank"] == "own") {
        if let Some(&c) = r["move"].as_u64().and_then(|m| lying.get(&m)) {
            *r = json!({"bank": "common", "move": c});
        }
    }
    Ok(())
}

/// The stance's motion inputs in the movement the donor stands in for (the walk back, ducking, the crouch while it goes
/// down): Tekken 2 has them first in its own (slots 0x19F..0x1AF), so that d, d/f, f+1 comes out of the crouch it
/// passes. A common move, every fighter's, becomes a copy of the set's own. The full crouch and the jumps have none.
fn motions_on_the_way(ctx: &Ctx, out: &mut Value, cancels: &mut Vec<Value>) -> Result<()> {
    // (the list from `start` on, the shared ones inlined)
    let list_of = |list: &[Value], start: usize| -> Vec<Value> {
        let mut lst = Vec::new();
        for e in list.iter().skip(start) {
            if e["kind"] == "call" {
                let s = ctx.shared_cancels.iter().skip(int(&e["dest"]) as usize);
                lst.extend(s.take_while(|s| s["kind"] != "return" && s["kind"] != "end").cloned());
                continue;
            }
            lst.push(e.clone());
            if e["kind"] == "end" {
                break;
            }
        }
        lst
    };
    let stance = int(&out["aliases"][NEUTRAL as usize]["move"]) as usize;
    let stance_list = list_of(cancels, int(&out["moves"][stance]["cancel_start"]) as usize);
    let motions: Vec<Value> = stance_list.iter().filter(|e| e["kind"] == "sequence").cloned().collect();
    let motions: Vec<Value> = motions.into_iter().filter(|e| MOTIONS.contains(&(int(&e["cmd"]) as u16))).collect();
    if motions.is_empty() {
        return Ok(());
    }
    const UP: i64 = 0x3800;
    let steps = |list: &[Value]| -> Vec<i64> {
        let held = |e: &&Value| {
            let c = int(&e["cmd"]);
            e["kind"] == "command"
                && c & 0xF == 0
                && c & 0x3FE0 != 0
                && c & UP == 0
                && [0, 0x30].contains(&int(&e["cond"]))
        };
        list.iter().filter(held).map(|e| int(&e["dest"])).collect()
    };
    let (mut open, mut seen) = (steps(&stance_list), BTreeSet::from([NEUTRAL]));
    while let Some(a) = open.pop() {
        if !seen.insert(a) {
            continue;
        }
        let r = out["aliases"].get(a as usize).cloned().unwrap_or(Value::Null);
        let Some(m) = r["move"].as_u64().map(|m| m as usize) else { continue };
        let (mv, entries) = match r["bank"].as_str() {
            Some("own") => (out["moves"][m].clone(), cancels.as_slice()),
            Some("common") => (ctx.common_t3[m].clone(), ctx.common_cancels.as_slice()),
            _ => continue,
        };
        let Some(start) = mv["cancel_start"].as_u64().filter(|_| matches!(int(&mv["posture"]["base"]), 1 | 2)) else {
            continue;
        };
        if int(&mv["active"][0]) != 0 {
            continue;
        }
        let lst = list_of(entries, start as usize);
        open.extend(steps(&lst));
        if lst.iter().any(|e| motions.iter().any(|x| x["cmd"] == e["cmd"])) {
            continue; // (Tekken 2's own walks)
        }
        let to = if r["bank"] == "own" {
            m
        } else {
            let n = arr(&out["moves"]).len();
            let mut copy = mv;
            copy["index"] = json!(n);
            list(&mut out["moves"])?.push(copy);
            out["aliases"][a as usize] = json!({"bank": "own", "move": n});
            n
        };
        out["moves"][to]["cancel_start"] = json!(cancels.len());
        cancels.extend(motions.iter().cloned());
        cancels.extend(lst);
    }
    Ok(())
}

/// A command's directions (bits 5..13; none: any).
fn dirs(cmd: i64) -> Vec<i64> {
    let d: Vec<i64> = (5..14).filter(|k| cmd >> k & 1 != 0).collect();
    if d.is_empty() { (5..14).collect() } else { d }
}

/// A list's button commands (its shared lists' too) with the direction and buttons each is the first to take:
/// (entry, direction, buttons). An entry of no condition and no window leaves them to none after it.
fn first_cells<'a>(list: &'a [Value], start: usize, shared: &'a [Value]) -> Vec<(&'a Value, i64, i64)> {
    let (mut out, mut taken) = (Vec::new(), BTreeSet::new());
    for e in list.iter().skip(start) {
        let sub: Vec<&Value> = if e["kind"] == "call" {
            let s = shared.iter().skip(int(&e["dest"]) as usize);
            s.take_while(|s| s["kind"] != "return" && s["kind"] != "end").collect()
        } else {
            vec![e]
        };
        for e in sub.into_iter().filter(|e| e["kind"] == "command" && int(&e["cmd"]) & 0xC000 == 0) {
            // (a held direction of no button, 0x10, takes it with any: 0 stands for all of them)
            let (cmd, b) = (int(&e["cmd"]), int(&e["cmd"]) & 0xF);
            let free = |d: i64| !taken.contains(&(d, b)) && !taken.contains(&(d, 0));
            for d in dirs(cmd).into_iter().filter(|&d| b != 0 && free(d)) {
                out.push((e, d, b));
            }
            if (b != 0 || cmd & 0x10 != 0)
                && int(&e["cond"]) == 0
                && int(&e["win_start"]) <= 1
                && int(&e["win_end"]) >= 255
            {
                taken.extend(dirs(cmd).into_iter().map(|d| (d, b)));
            }
        }
        if e["kind"] == "end" {
            break;
        }
    }
    out
}

/// A Tekken 2 move's voices (its sound list, 0x80073174) as port sound entries: type 4 / 5 a voice on frame 1 (type
/// 2), 6 a timed script (the throws' voices and slams: type 8); a move with damage (+0xE, the +0x48 the random voice
/// tests) that neither voices nor locks (type 7 arg 2) gets the random attack voice (the port's type 10: Tekken 3's
/// type 9 means other things, and the fighters keep Tekken 3 common moves).
fn voice_entries(ctx: &mut Ctx, t2: &T2Set, r: Mv, damage: i64) -> Result<Vec<Value>> {
    let (mut out, mut random) = (Vec::new(), damage > 0);
    for (typ, i) in t2.sounds(r)? {
        if typ == 4 || typ == 5 {
            random &= typ == 5;
            if let Some(&v) = ctx.voice_index.get(&i) {
                out.push(json!({"type": 2, "index": v, "raw": 2 << 12 | v}));
            }
        } else if typ == 6 && ctx.script.is_some() {
            if let Some(script) = ctx.script.as_mut()
                && let Some(k) = script(i)?
            {
                out.push(json!({"type": 8, "index": k, "raw": 8 << 12 | k}));
            }
        } else if typ == 7 && i == 2 {
            random = false;
        }
    }
    if random {
        out.push(json!({"type": 10, "index": 0, "raw": 10 << 12}));
    }
    Ok(out)
}

/// A Tekken 2 move's swing and hit sounds (its sound list, 0x80073174, through the table 0x8004EC98 = 0x200 | index
/// − 3: bank-2 sound index − 3, in the fighter's own bank at sfx entry SYSTEM_START + n): type 2 (11..14) the swing on
/// the first active frame (0x80073390: the port's type 6), type 3 (3..10) the hit sound as it lands (0x800733B0: the
/// port's impact, type 1). Blocks and K.O.s play the sound player's own (sound.json `system_impacts`).
fn hit_entries(ctx: &Ctx, t2: &T2Set, r: Mv) -> Result<Vec<Value>> {
    let mut out = Vec::new();
    for (typ, i) in t2.sounds(r)? {
        let k = ctx.system_start + i as i64 - 3;
        if typ == 2 && (11..=14).contains(&i) {
            out.push(json!({"type": 6, "index": k, "raw": 6 << 12 | k}));
        } else if typ == 3 && (3..=10).contains(&i) {
            out.push(json!({"type": 1, "index": k, "raw": 1 << 12 | k}));
        }
    }
    Ok(out)
}

/// Tekken 2 timed properties as Tekken 3's; the throw's damage at its impact (op 0, the first one).
fn t3_properties(t2: &T2Set, r: Mv, damage: i64) -> Result<Vec<Value>> {
    let (mut out, mut dealt) = (Vec::new(), false);
    for (frame, arg, op) in t2.properties(r)? {
        if let Some(p) = prop_op(op) {
            out.push(json!({"frame": frame, "op": p, "arg": arg}));
        } else if op == 0 && !dealt && damage != 0 {
            out.push(json!({"frame": frame, "op": 0x0B, "arg": damage}));
            dealt = true;
        }
    }
    if damage != 0 && !dealt {
        out.push(json!({"frame": (motion_frames(t2, r)? as i64 * 2 / 3).max(1), "op": 0x0B, "arg": damage}));
    }
    Ok(out)
}

/// The first free alias after the transplanted moves', below the victims'.
fn new_alias(out: &mut Value) -> Result<usize> {
    let a = list(&mut out["aliases"])?;
    let i = (ALIAS_BASE..VICTIM_ALIASES)
        .find(|&i| a.get(i).is_none_or(|x| x["bank"] == "none"))
        .context("too many aliases")?;
    if i == a.len() {
        a.push(json!({"bank": "none", "move": null}));
    }
    Ok(i)
}

fn add_move(out: &mut Value, mut mv: Value) -> Result<usize> {
    let moves = list(&mut out["moves"])?;
    let i = moves.len();
    obj(&mut mv)?.insert("index".into(), json!(i));
    moves.push(mv);
    Ok(i)
}

/// Each Tekken 2 throw (attempt -> on cond 0x2C its connect move -> cond 0x02 front / 0x03 side, a held direction
/// picking a variant) as a Tekken 3 throw: the thrower's move (Tekken 2 motion, properties, damage at the impact;
/// reaction = a new throw_victims entry naming the victim's move, which goes into this set: victims play the
/// thrower's), linked with transition 0x21. The donor's 1+3 / 2+4 attempts (motion, active frames, distance) are
/// re-pointed at the slot 0x299 / 0x29A throws (Tekken 3's front cond 2 at Tekken 2's 0x02, its back and sides 3..5
/// at 0x03; a cond Tekken 2 lacks keeps the donor's throw); a command throw's attempt (a transplanted move with a
/// cond 0x2C entry: Nina's 1+2, King's d/b+1+2...) grabs as the donor's attempt does and links to its own throws. A
/// throw goes on to its next parts (Nina's and King's chains: `throw_move`).
#[allow(clippy::too_many_arguments)]
fn add_throws(
    ctx: &mut Ctx,
    t2: &T2Set,
    donor: &Value,
    out: &mut Value,
    cancels: &mut Vec<Value>,
    own_motions: &[usize],
    throw_victims: &mut Vec<Value>,
    moves: &[Mv],
) -> Result<()> {
    let d_aliases = arr(&donor["aliases"]);
    let d_moves = arr(&donor["moves"]);
    // a victim's move of the donor to start from (posture lying, its break / getting-up list): the first throw
    // victim the donor has as its own
    let donor_victim = throw_victims.iter().map(int).find_map(|a| {
        let r = d_aliases.get(usize::try_from(a).ok()?)?;
        if r["bank"] != "own" {
            return None;
        }
        let m = d_moves.get(int(&r["move"]) as usize)?;
        (int(&m["posture"]["base"]) == 4).then_some(m)
    });
    let Some(donor_victim) = donor_victim else {
        return Ok(());
    };
    let mut thrower = Throws { t2, own_motions, donor_victim, escape: escape_entry(donor), made: HashMap::new() };
    let donor_entries: Vec<(i64, Value)> =
        iter_donor_entries(ctx, donor)?.iter().map(|c| (int(&c["cmd"]) & 0xF, c["dest"].clone())).collect();
    // the connect move's throws in its list's order: (the held directions' cmd, Tekken 2 cond, the thrower's alias)
    let mut links_of = |connect: Mv, out: &mut Value, cancels: &mut Vec<Value>| -> Result<Vec<(u16, u8, i64)>> {
        let mut links = Vec::new();
        for e in t2.entries(connect)? {
            if e.0 != 0xFFFF
                && (e.2 == 2 || e.2 == 3)
                && t2.gate(e.1)
                && let Some(r) = t2.slot(e.4 as i64)?
            {
                links.push((e.0, e.2, thrower.throw_move(ctx, out, cancels, throw_victims, r)?));
            }
        }
        Ok(links)
    };
    // an attempt's entries for Tekken 3's cond, made from a donor attempt's entry
    let entries = |links: &[(u16, u8, i64)], template: &Value, cond: i64| -> Vec<Value> {
        let t2cond = if cond == 2 { 2 } else { 3 };
        let mut lst = Vec::new();
        for &(cmd, _, dest) in links.iter().filter(|l| l.1 == t2cond) {
            let mut c = template.clone();
            (c["cmd"], c["input"], c["cond"], c["dest"]) =
                (json!(cmd), json!(input_name(cmd)), json!(cond), json!(dest));
            lst.push(c);
        }
        lst
    };
    let mut template: Option<(Value, Value)> = None;

    for (slot, button) in THROW_ATTEMPTS {
        let attempt = t2.slot(slot as i64)?.context("no throw attempt move")?;
        let Some(connect) = connect_of(t2, attempt)? else { continue };
        let links = links_of(connect, out, cancels)?;
        // the donor's attempts for this button (every alias its lists use for a 1+3 / 2+4 attempt)
        for (a, r) in d_aliases.iter().enumerate() {
            if r["bank"] != "own" {
                continue;
            }
            let mi = int(&r["move"]);
            let m = idx(&donor["moves"], mi)?;
            if m["reaction"]["table"] != "throw_victims"
                || zero_active(m)
                || int(&m["attack_mask"]["raw"]) & 0x400000 == 0
            {
                continue;
            }
            let lst: Vec<&Value> = arr(&donor["cancels"]).iter().skip(int(&m["cancel_start"]) as usize).collect();
            if !lst.iter().take(8).any(|c| int(&c["cond"]) == 2) {
                continue;
            }
            if !donor_entries.iter().any(|(b, d)| *b == button && *d == json!(a)) {
                continue;
            }
            let mut new = idx(&out["moves"], mi)?.clone();
            obj(&mut new)?.insert("cancel_start".into(), json!(cancels.len()));
            for c in lst {
                let cond = int(&c["cond"]);
                let ours =
                    if c["kind"] == "command" && (2..=5).contains(&cond) { entries(&links, c, cond) } else { vec![] };
                if cond == 2 && template.is_none() {
                    template = Some((m.clone(), c.clone()));
                }
                if ours.is_empty() {
                    cancels.push(c.clone());
                } else {
                    cancels.extend(ours);
                }
                if c["kind"] == "end" {
                    break;
                }
            }
            let i = add_move(out, new)?;
            out["aliases"][a] = json!({"bank": "own", "move": i});
        }
    }
    // the command throws: the transplanted attempt grabs as the donor's does (its reaction, contact and flags), the
    // links first, then its own list
    let Some((tm, tc)) = template else { return Ok(()) };
    for (i, &r) in moves.iter().enumerate() {
        let Some(connect) = connect_of(t2, r)? else { continue };
        let m = int(&out["aliases"][ALIAS_BASE + i]["move"]) as usize;
        if int(&out["moves"][m]["active"][0]) == 0 {
            continue;
        }
        let links = links_of(connect, out, cancels)?;
        if links.is_empty() {
            continue;
        }
        let mv = &mut out["moves"][m];
        for k in ["damage", "damage_type", "attack_mask", "reaction", "close_range", "hitstop", "flags24"] {
            mv[k] = tm[k].clone();
        }
        let start = int(&mv["cancel_start"]) as usize;
        mv["cancel_start"] = json!(cancels.len());
        let end =
            cancels.iter().skip(start).position(|c| c["kind"] == "end").context("a command list without its END")?;
        let own: Vec<Value> = cancels[start..=start + end].to_vec();
        for cond in 2..=5 {
            cancels.extend(entries(&links, &tc, cond));
        }
        cancels.extend(own);
    }
    // the reversals (Nina's and Anna's b+1+4 / b+2+3): the entries that catch a high or mid attack by the limb it
    // strikes with (cond 0x3B, a slot) are Tekken 3's 0x49, its counter throws linked as Tekken 3's (0x21)
    // shortcut: the throws picked by the attack's motion or slot (0x3C, 0x3D) are left to the limb's: Tekken 2's own
    // motions and slots, which a Tekken 3 opponent's attacks have not
    for (i, &r) in moves.iter().enumerate() {
        let mut catches = Vec::new();
        for (cmd, req, cond, param, dest, _, ws, we, tk) in t2.entries(r)? {
            if cond != 0x3B || !t2.gate(req) {
                continue;
            }
            let Some(to) = t2.slot(dest as i64)? else { continue };
            let a = thrower.throw_move(ctx, out, cancels, throw_victims, to)?;
            catches.push(json!({"cmd": cmd, "kind": "command", "input": input_name(cmd), "req": 0, "cond": 0x49,
                                "param": param, "dest": a, "win_start": ws, "win_end": we, "exec": tk, "transition": 0x21}));
        }
        if catches.is_empty() {
            continue;
        }
        let m = int(&out["aliases"][ALIAS_BASE + i]["move"]) as usize;
        let start = int(&out["moves"][m]["cancel_start"]) as usize;
        let end = cancels.iter().skip(start).position(|c| c["kind"] == "end").context("a list without its END")?;
        let own = cancels[start..=start + end].to_vec();
        out["moves"][m]["cancel_start"] = json!(cancels.len());
        cancels.extend(catches);
        cancels.extend(own);
    }
    Ok(())
}

/// The connect move a Tekken 2 attempt goes on to when it grabs (cond 0x2C, +0x8B).
fn connect_of(t2: &T2Set, attempt: Mv) -> Result<Option<Mv>> {
    for e in t2.entries(attempt)? {
        if e.0 != 0xFFFF && e.2 == 0x2C {
            return t2.slot(e.4 as i64);
        }
    }
    Ok(None)
}

/// The move a throw's `r` goes on to by itself, when it is the thrower's own up to the stance: King lies beside his
/// victim after his longer throws and gets up. A part with a victim is a throw still ([`next_part`]).
fn getting_up(t2: &T2Set, r: Mv) -> Result<Option<Mv>> {
    let next = t2.fields(r)?.next as i64;
    if matches!(next, 0 | 1 | 3) || !(0..0x703).contains(&next) {
        return Ok(None);
    }
    let Some(to) = t2.slot(next)?.filter(|to| !to.common) else { return Ok(None) };
    Ok((matches!(t2.fields(to)?.next, 1 | 3) && !has_victim(t2, to)?).then_some(to))
}

/// The throw's part that a throw's `r` goes on to by itself: the first part may hold on, the next one hurt (King's
/// front throw: 70 at the second).
fn next_part(t2: &T2Set, r: Mv) -> Result<Option<Mv>> {
    let next = t2.fields(r)?.next as i64;
    if matches!(next, 0 | 1 | 3) || !(0..0x703).contains(&next) {
        return Ok(None);
    }
    Ok(match t2.slot(next)? {
        Some(to) if !to.common && to != r && has_victim(t2, to)? => Some(to),
        _ => None,
    })
}

/// Whether a move is a throw's: its reaction entry names its victim's move.
fn has_victim(t2: &T2Set, r: Mv) -> Result<bool> {
    let victim = t2.reaction_entry(t2.fields(r)?.reaction)?[17] as i64;
    Ok(victim > 0 && t2.slot(victim)?.is_some())
}

/// What makes a fighter's Tekken 2 throws.
struct Throws<'a> {
    t2: &'a T2Set<'a>,
    own_motions: &'a [usize],
    /// a victim's move of the donor to start from
    donor_victim: &'a Value,
    /// a donor victim's entry breaking free
    escape: Option<Value>,
    /// the throwers' moves made: their aliases
    made: HashMap<Mv, i64>,
}

/// The first entry of the donor's victims that breaks free (conds 0x3A..0x3C: 1, 2, 1+2).
fn escape_entry(donor: &Value) -> Option<Value> {
    arr(&donor["cancels"]).iter().find(|e| (0x3A..=0x3C).contains(&int(&e["cond"]))).cloned()
}

/// A throw's escape: the thrower's entries of conds 0x2F..0x32 (the victim's +0x9C..0x9F: 1+3, 2+4, 1+2, 3+4 pressed)
/// -> Tekken 3's cond of its button (its 1+3 throws are broken with 1, the 2+4 ones with 2).
fn escape_cond(cond: u8) -> Option<i64> {
    match cond {
        0x2F => Some(0x3A),
        0x30 => Some(0x3B),
        0x31 | 0x32 => Some(0x3C),
        _ => None,
    }
}

impl Throws<'_> {
    /// Where a throw's move goes on by itself (its END's slot): his getting up ([`getting_up`]), lying, or the stance.
    fn ends(&mut self, ctx: &mut Ctx, out: &mut Value, cancels: &mut Vec<Value>, r: Mv) -> Result<i64> {
        let t2 = self.t2;
        if let Some(to) = getting_up(t2, r)? {
            return match self.made.get(&to) {
                Some(&a) => Ok(a),
                None => self.getting_up_move(ctx, out, cancels, to),
            };
        }
        let end = t2.entries(r)?.into_iter().find(|e| e.0 == 0xFFFF).map(|e| e.4 as i64);
        Ok(end.map(|k| lying_alias(t2, k)).transpose()?.flatten().unwrap_or(NEUTRAL))
    }

    /// The thrower's part after its throw (`r`), played to its end and back to the stance.
    fn getting_up_move(&mut self, ctx: &mut Ctx, out: &mut Value, cancels: &mut Vec<Value>, r: Mv) -> Result<i64> {
        let t2 = self.t2;
        let f = t2.fields(r)?;
        let n = arr(&out["moves"]).len();
        let posture =
            if f.posture & 0x40 != 0 { self.donor_victim["posture"].clone() } else { json!({"raw": 0x842, "base": 2}) };
        let mv = json!({"anim": clip_name(t2, r, self.own_motions)?, "frames": motion_frames(t2, r)?, "motion_tag": n,
                        "posture": posture, "attack_mask": {"raw": 0, "mask": 0, "level": 0, "level_name": "none"},
                        "next": {"alias": NEUTRAL, "hi": f.turn}, "damage": 0, "damage_type": 0, "air_drift": 0, "active": [0, 0],
                        "hitstop": 0, "reaction": {"index": 0, "table": "reactions"}, "close_range": 0,
                        "flags24": {"raw": 0x30000000, "camera_script": 0}, "bytes_18": {}, "cancel_start": cancels.len(),
                        "properties": t3_properties(t2, r, 0)?, "sounds": voice_entries(ctx, t2, r, 0)?, "source": f.source(r)});
        cancels.push(end_entry(NEUTRAL, 0, 0, 0, 6));
        let i = add_move(out, mv)?;
        let a = new_alias(out)?;
        out["aliases"][a] = json!({"bank": "own", "move": i});
        self.made.insert(r, a as i64);
        Ok(a as i64)
    }

    /// Where a victim's move goes on to: its feet, its crouch (slots 0x57, 0x248), lying, or a move of the thrower's for
    /// it (slot 0x137: Wang's victim comes to a stand by itself).
    fn victim_ends(
        &mut self,
        out: &mut Value,
        cancels: &mut Vec<Value>,
        throw_victims: &mut Vec<Value>,
        v: Mv,
    ) -> Result<i64> {
        let t2 = self.t2;
        let next = t2.fields(v)?.next as i64;
        match next {
            1 | 3 => return Ok(NEUTRAL),
            0x57 | 0x248 => return Ok(CROUCH),
            _ => {}
        }
        if let Some(a) = lying_alias(t2, next)? {
            return Ok(a);
        }
        // (P.Jack's 0x1AD is every fighter's own run, cut by his strike on its first frame)
        let own = if next == 0x1AD { None } else { t2.slot(next)?.filter(|to| !to.common && *to != v) };
        let Some(to) = own.filter(|&to| t2.fields(to).is_ok_and(|f| matches!(f.next, 1 | 3))) else { return Ok(153) };
        let f = t2.fields(to)?;
        let n = arr(&out["moves"]).len();
        let mut mv = self.donor_victim.clone();
        let o = obj(&mut mv)?;
        o.insert("anim".into(), json!(clip_name(t2, to, self.own_motions)?));
        o.insert("frames".into(), json!(motion_frames(t2, to)?));
        o.insert("posture".into(), json!({"raw": 0x842, "base": 2}));
        o.insert("next".into(), json!({"alias": NEUTRAL, "hi": f.turn}));
        o.insert("properties".into(), json!(t3_properties(t2, to, 0)?));
        o.insert("motion_tag".into(), json!(n));
        o.insert("source".into(), f.source(to));
        o.insert("cancel_start".into(), json!(cancels.len()));
        cancels.push(end_entry(NEUTRAL, 0, 0, 0, 6));
        self.victim_alias(out, throw_victims, mv)
    }

    /// Adds a victim's move under an alias apart from every other set's (a victim plays its own set's alias of that
    /// number first, 0x8002D75C).
    fn victim_alias(&self, out: &mut Value, throw_victims: &mut Vec<Value>, mv: Value) -> Result<i64> {
        let va = VICTIM_ALIASES + throw_victims.len();
        let aliases = self::list(&mut out["aliases"])?;
        if aliases.len() <= va {
            aliases.resize(va + 1, json!({"bank": "none", "move": null}));
        }
        let vi = add_move(out, mv)?;
        out["aliases"][va] = json!({"bank": "own", "move": vi});
        throw_victims.push(json!(va));
        Ok(va as i64)
    }

    /// The thrower's move `r` with its victim's (what the thrower's list breaks it with is the victim's to press), and
    /// the parts its list goes on to on an input, each a throw again: -> its alias.
    fn throw_move(
        &mut self,
        ctx: &mut Ctx,
        out: &mut Value,
        cancels: &mut Vec<Value>,
        throw_victims: &mut Vec<Value>,
        r: Mv,
    ) -> Result<i64> {
        if let Some(&a) = self.made.get(&r) {
            return Ok(a);
        }
        let (t2, own_motions) = (self.t2, self.own_motions);
        let f = t2.fields(r)?;
        let list: Vec<Ent> = t2.entries(r)?.into_iter().filter(|e| t2.gate(e.1)).collect();
        let clip = clip_name(t2, r, own_motions)?;
        let vslot = t2.reaction_entry(f.reaction)?[17];
        let v = t2.slot(vslot as i64)?.context("a throw without its victim's move")?;
        // the victim's move: the thrower's Tekken 2 motion for it, lying at the end (face up / down), or on its feet
        let vf = t2.fields(v)?;
        let vends = self.victim_ends(out, cancels, throw_victims, v)?;
        let mut vmv = self.donor_victim.clone();
        let n_moves = arr(&out["moves"]).len();
        let o = obj(&mut vmv)?;
        o.insert("anim".into(), json!(clip_name(t2, v, own_motions)?));
        o.insert("frames".into(), json!(motion_frames(t2, v)?));
        o.insert("next".into(), json!({"alias": vends, "hi": lying_turn(t2, vf.next as i64, vf.turn)?}));
        o.insert("properties".into(), json!(t3_properties(t2, v, 0)?));
        o.insert("motion_tag".into(), json!(n_moves));
        o.insert("source".into(), vf.source(v));
        o.insert("cancel_start".into(), json!(cancels.len()));
        for e in &list {
            if let (Some(cond), Some(mut c)) = (escape_cond(e.2), self.escape.clone()) {
                (c["cond"], c["win_start"], c["win_end"]) = (json!(cond), json!(e.6), json!(e.7));
                cancels.push(c);
            }
        }
        cancels.push(end_entry(vends, 0, 0, 0, 6));
        self.victim_alias(out, throw_victims, vmv)?;
        let victim_entry = throw_victims.len() - 1;
        // the thrower's move
        let n_moves = arr(&out["moves"]).len();
        let props = t3_properties(t2, r, f.damage as i64)?;
        let sounds = voice_entries(ctx, t2, r, f.damage as i64)?;
        let ends = self.ends(ctx, out, cancels, r)?;
        let hi = if getting_up(t2, r)?.is_some() { f.turn } else { end_turn(t2, r)? };
        let tmv = json!({"anim": clip, "frames": motion_frames(t2, r)?, "motion_tag": n_moves,
                         "posture": {"raw": 0x842, "base": 2}, "attack_mask": {"raw": 0x800, "mask": 0x800, "level": 8, "level_name": "throw_link"},
                         "next": {"alias": ends, "hi": hi}, "damage": 0, "damage_type": 0, "air_drift": 0, "active": [0, 0],
                         "hitstop": 0, "reaction": {"index": victim_entry, "table": "throw_victims"}, "close_range": 0,
                         "flags24": {"raw": 0x30000000, "camera_script": 0}, "bytes_18": {},
                         "properties": props, "sounds": sounds, "source": f.source(r)});
        let i = add_move(out, tmv)?;
        let ta = new_alias(out)?;
        out["aliases"][ta] = json!({"bank": "own", "move": i});
        self.made.insert(r, ta as i64);
        // its next parts, then its list
        let mut parts = Vec::new();
        for &(cmd, _, cond, _, dest, _, ws, we, tk) in &list {
            if cmd == 0xFFFF || cond != 0 || (cmd & 0xC000 != 0 && !MOTIONS.contains(&cmd)) {
                continue;
            }
            let Some(to) = t2.slot(dest as i64)? else { continue };
            // (a throw's part names its victim's move; what does not is no throw)
            if !has_victim(t2, to)? {
                continue;
            }
            let a = self.throw_move(ctx, out, cancels, throw_victims, to)?;
            let kind = if MOTIONS.contains(&cmd) { "sequence" } else { "command" };
            parts.push(json!({"cmd": cmd, "kind": kind, "input": input_name(cmd), "req": 0, "cond": 0, "param": 0,
                              "dest": a, "win_start": ws, "win_end": we, "exec": tk, "transition": 0x21}));
        }
        // (the part it goes on to by itself, when no entry says so)
        if let Some(to) = next_part(t2, r)? {
            let a = self.throw_move(ctx, out, cancels, throw_victims, to)?;
            if parts.iter().all(|p| p["dest"] != a) {
                let n = motion_frames(t2, r)? as i64;
                parts.push(
                    json!({"cmd": 0x10, "kind": "command", "input": input_name(0x10), "req": 0, "cond": 0, "param": 0,
                                  "dest": a, "win_start": 1, "win_end": (n - 1).max(1), "exec": n, "transition": 0x21}),
                );
            }
        }
        out["moves"][i]["cancel_start"] = json!(cancels.len());
        cancels.extend(parts);
        cancels.push(end_entry(ends, 0, 0, 0, 6));
        Ok(ta as i64)
    }
}

fn iter_donor_entries<'v>(ctx: &'v Ctx, donor: &'v Value) -> Result<Vec<&'v Value>> {
    let st = idx(&donor["moves"], int(&donor["aliases"][NEUTRAL as usize]["move"]))?;
    let mut out = Vec::new();
    for e in arr(&donor["cancels"]).iter().skip(int(&st["cancel_start"]) as usize) {
        if e["kind"] == "call" {
            out.extend(
                ctx.shared_cancels
                    .iter()
                    .skip(int(&e["dest"]) as usize)
                    .take_while(|s| s["kind"] != "return" && s["kind"] != "end"),
            );
        } else if e["kind"] == "end" {
            break;
        } else {
            out.push(e);
        }
    }
    Ok(out)
}

/// A donor entry leading to one of the donor's own attacks (throws excepted).
fn donor_attack(donor: &Value, e: &Value) -> bool {
    if e["kind"] != "command" && e["kind"] != "sequence" {
        return false;
    }
    let Some(a) = arr(&donor["aliases"]).get(int(&e["dest"]) as usize) else {
        return false;
    };
    if a["bank"] != "own" {
        return false;
    }
    let m = &donor["moves"][int(&a["move"]) as usize];
    !zero_active(m) && m["reaction"]["table"] != "throw_victims"
}

pub fn motion_frames(t2: &T2Set, r: Mv) -> Result<u8> {
    let o = t2.motion(r)? as usize;
    let (buf, at) = if r.common { (&t2.d.exe[..], (COMMON_MOTIONS - EXE) as usize + o) } else { (&t2.mv[..], o) };
    buf.get(at).copied().context("a motion past its record")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A held direction of no button takes it with every button (u+1 jumps); a windowed or conditional entry leaves its
    /// cells to the entries after it; a call's entries count in its place.
    #[test]
    fn the_first_entry_takes_a_direction_and_buttons() {
        let e = |cmd: i64, dest: i64, cond: i64, win: [i64; 2]| json!({"kind": "command", "cmd": cmd, "dest": dest, "cond": cond, "win_start": win[0], "win_end": win[1]});
        let (u, n, all) = (1 << 12, 1 << 9, [1, 255]);
        let list =
            [e(u | 0x10, 1, 0, all), e(n | 1, 2, 0, [1, 5]), json!({"kind": "call", "dest": 0}), e(1, 4, 0, all)];
        let shared = [e(n | 1, 3, 7, all), json!({"kind": "return"})];
        let first = |d: i64, b: i64| -> Vec<i64> {
            first_cells(&list, 0, &shared).iter().filter(|c| c.1 == d && c.2 == b).map(|c| int(&c.0["dest"])).collect()
        };
        assert_eq!(first(12, 1), [] as [i64; 0]);
        assert_eq!(first(9, 1), [2, 3, 4]);
        assert_eq!(first(5, 1), [4]);
    }
}
