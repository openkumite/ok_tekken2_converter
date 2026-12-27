//! The hit reactions of the Tekken 2 fighters' attacks (docs/reference/tekken2/engine.md): an attack names an entry of
//! 0x8003E5B4, 7 parameters and 11 slots of the victim's own moves (its set's, else the attacker's: 0x80067234). Tekken
//! 3's reactions.json has the same table with the sides apart, so each entry becomes one of its entries, each slot's move
//! one of the set's under an alias every Tekken 2 fighter has in common.
use super::*;

/// The pushback curves: 10 s16 each, frames of a constant speed, the speed, 8 impulses.
const CURVES: u32 = 0x8003E1DC;
/// The curves' indices in reactions.json, after Tekken 3's own.
const CURVE_BASE: i64 = 10_000;
/// The reaction moves' aliases, after the throw victims'.
const REACTION_ALIASES: usize = 0x1C00;
/// Tekken 3's aliases whose lists a reaction takes: a stagger that guards again (common_156), the fall on the back
/// (common_178, its rolls away at the landing, frame 38).
const STAGGER: usize = 2341;
const FALL: (usize, i64) = (2556, 38);
/// Tekken 3's 14 victim slots (standing, crouching: front, counter hit, both sides, back, block; lying face up, face
/// down) in Tekken 2's entry, which has no sides: within a quarter turn it is the front (0x80068B9C).
const SLOTS: [usize; 14] = [7, 11, 9, 13, 7, 11, 7, 11, 8, 12, 10, 14, 15, 16];

/// The reactions all the Tekken 2 fighters' attacks have.
pub struct Reactions {
    /// the entries' numbers, and in reactions.json from here on
    rids: Vec<i16>,
    base: usize,
    /// the victims' slots, and those their moves go on to
    slots: Vec<i64>,
}

impl Reactions {
    /// From the fighters' sets: (block, the character its gates test).
    pub fn new(disc: &Disc, fighters: impl Iterator<Item = (usize, i64)>, base: usize) -> Result<Self> {
        let sets = fighters.map(|(b, ch)| T2Set::new(disc, b, ch)).collect::<Result<Vec<_>>>()?;
        let mut rids = BTreeSet::new();
        for t2 in &sets {
            for r in graph(t2)?.1 {
                let f = t2.fields(r)?;
                if f.active.0 != 0 {
                    rids.insert(f.reaction);
                }
            }
        }
        let mut open: Vec<i64> = Vec::new();
        if let Some(t2) = sets.first() {
            for &rid in &rids {
                let e = t2.reaction_entry(rid)?;
                open.extend(SLOTS.map(|c| i64::from(e[c])));
            }
        }
        let mut slots = BTreeSet::new();
        while let Some(k) = open.pop() {
            if k <= 1 || !slots.insert(k) {
                continue;
            }
            for t2 in &sets {
                if let Some(r) = t2.slot(k)? {
                    open.extend(part(t2, r)?.map(|e| i64::from(e.4)));
                }
            }
        }
        Ok(Self { rids: rids.into_iter().collect(), base, slots: slots.into_iter().collect() })
    }

    /// Where reactions.json has an attack's entry.
    pub fn index(&self, rid: i16) -> Option<usize> {
        self.rids.binary_search(&rid).ok().map(|i| self.base + i)
    }

    fn alias(&self, slot: i64) -> i64 {
        match self.slots.binary_search(&slot) {
            Ok(i) => (REACTION_ALIASES + i) as i64,
            Err(_) if slot == 1 => NEUTRAL,
            Err(_) => 0,
        }
    }

    /// Puts the entries and their curves behind Tekken 3's own.
    pub fn write(&self, t2: &T2Set, json: &mut Value) -> Result<()> {
        let mut curves = BTreeSet::new();
        let mut entries = Vec::new();
        for (i, &rid) in self.rids.iter().enumerate() {
            let e = t2.reaction_entry(rid)?;
            let mut params: Vec<i64> = e[..7].iter().map(|&p| i64::from(p)).collect();
            for k in [1, 3, 5, 6] {
                curves.insert(params[k]);
                params[k] += CURVE_BASE;
            }
            let victims: Vec<i64> = SLOTS.iter().map(|&c| self.alias(i64::from(e[c]))).collect();
            entries.push(json!({"index": self.base + i, "victims": victims, "params": params, "t2": rid}));
        }
        let all = list(&mut json["entries"])?;
        all.truncate(self.base);
        all.extend(entries);
        let all = list(&mut json["pushback_curves"]["entries"])?;
        all.retain(|c| int(&c["index"]) < CURVE_BASE);
        for c in curves {
            let at = i64::from(CURVES - EXE) + 2 * c;
            let v = (0..10).map(|k| i16at(&t2.d.exe, at + 2 * k)).collect::<Result<Vec<_>>>()?;
            all.push(json!({"index": CURVE_BASE + c, "constant_frames": v[0], "velocity": v[1], "impulses": v[2..]}));
        }
        Ok(())
    }

    /// The set's own moves for the slots.
    fn moves(&self, t2: &T2Set) -> Result<Vec<(i64, Mv)>> {
        let own = self.slots.iter().map(|&k| Ok(t2.slot(k)?.map(|r| (k, r)))).collect::<Result<Vec<_>>>()?;
        Ok(own.into_iter().flatten().collect())
    }

    /// The common moves among them, whose clips the fighter needs.
    pub fn common_moves(&self, t2: &T2Set) -> Result<Vec<Mv>> {
        Ok(self.moves(t2)?.into_iter().map(|(_, r)| r).filter(|r| r.common).collect())
    }

    /// The moves that block a hit.
    pub fn guards(&self, t2: &T2Set) -> Result<Vec<Mv>> {
        let guards = self.moves(t2)?.into_iter().map(|(_, r)| Ok(guards(&t2.fields(r)?).then_some(r)));
        Ok(guards.collect::<Result<Vec<_>>>()?.into_iter().flatten().collect())
    }

    /// Adds the moves to a set (`out`, its lists `cancels`), each under its slot's alias.
    pub(super) fn add(
        &self,
        ctx: &mut Ctx,
        t2: &T2Set,
        out: &mut Value,
        cancels: &mut Vec<Value>,
        own_motions: &[usize],
    ) -> Result<()> {
        let aliases = list(&mut out["aliases"])?;
        anyhow::ensure!(aliases.len() <= REACTION_ALIASES, "too many throw victims: {:#x} aliases", aliases.len());
        aliases.resize(REACTION_ALIASES + self.slots.len(), json!({"bank": "none", "move": null}));
        for (slot, r) in self.moves(t2)? {
            let alias = self.alias(slot);
            let f = t2.fields(r)?;
            let n = motion_frames(t2, r)?;
            let raw = t2.raw(r);
            let air: [u8; 4] = raw.get(0x12..0x16).context("a short move")?.try_into()?;
            let list = t2.entries(r)?;
            let end = list.iter().find(|e| e.0 == 0xFFFF).copied();
            let to = if f.next != 0 { f.next as i64 } else { end.map_or(1, |e| i64::from(e.4)) };
            let (next, turn) = match to {
                0x57 | 0x248 => (CROUCH, f.turn),
                k => (lying_alias(t2, k)?.unwrap_or(NEUTRAL), lying_turn(t2, k, f.turn)?),
            };
            let posture = match f.posture & 0x7F {
                0x22 => json!({"raw": 0x1052, "base": 2}),
                0x11 => json!({"raw": 0x2829, "base": 1}),
                0x10 => json!({"raw": 0x2021, "base": 1}),
                p if p & 4 != 0 => json!({"raw": 0x4C02, "base": 2}),
                _ => json!({"raw": 0x842, "base": 2}),
            };
            // (the commit bits are Tekken 2's own, the high ones of its next word)
            let flags = u32at(raw, 0xC)? & 0xF000_0000 | if guards(&f) { 0x100 } else { 0x4_0100 };
            let window = if air[1] != 0 {
                json!({"jump_start": air[1], "jump_end": air[2], "hold_frame": air[3]})
            } else {
                json!({})
            };
            let sounds = voice_entries(ctx, t2, r, 0)?;
            let mv = json!({"anim": clip_name(t2, r, own_motions)?, "frames": n, "motion_tag": 0, "posture": posture,
                            "attack_mask": {"raw": 0, "mask": 0, "level": 0, "level_name": "none"},
                            "next": {"alias": next, "hi": turn}, "damage": 0, "damage_type": 0, "air_drift": 0,
                            "active": [0, 0], "hitstop": 0, "reaction": {"index": 0, "table": "reactions"}, "close_range": 0,
                            "flags24": {"raw": flags, "camera_script": 0}, "bytes_18": window, "cancel_start": cancels.len(),
                            "properties": t3_properties(t2, r, 0)?, "sounds": sounds, "source": f.source(r)});
            // its list: what a fall can do as it lands, or from where a stagger guards again (back held, in Tekken 2
            // a guarding move of its own), Tekken 3's; its next part; its end
            if air[1] != 0 && next == 153 && turn == 0 {
                let late = i64::from(air[2]) - FALL.1;
                for mut c in list_of(ctx, out, FALL.0) {
                    for k in ["win_start", "win_end", "exec"] {
                        c[k] = json!(int(&c[k]) + late);
                    }
                    if int(&c["dest"]) == FALL.0 as i64 {
                        c["dest"] = json!(alias);
                    }
                    cancels.push(c);
                }
            }
            let guard = list.iter().find(|e| {
                e.0 == 0x110
                    && t2
                        .slot(i64::from(e.4))
                        .ok()
                        .flatten()
                        .and_then(|g| t2.fields(g).ok())
                        .is_some_and(|g| guards(&g))
            });
            if let Some(e) = guard {
                for mut c in list_of(ctx, out, STAGGER) {
                    if int(&c["dest"]) == STAGGER as i64 {
                        (c["dest"], c["win_start"], c["win_end"], c["exec"]) =
                            (json!(alias), json!(e.6), json!(e.6), json!(e.6));
                    }
                    cancels.push(c);
                }
            }
            if let Some(e) = part(t2, r)? {
                cancels.push(
                    json!({"cmd": 0x10, "kind": "command", "input": input_name(0x10), "req": 0, "cond": 0, "param": 0,
                                    "dest": self.alias(i64::from(e.4)), "win_start": e.6, "win_end": e.7, "exec": e.8,
                                    "transition": transition3(e.5)}),
                );
            }
            let (from, until, at) = end.filter(|e| e.8 != 0).map_or((n, 255, n), |e| (e.6, e.7, e.8));
            cancels.push(end_entry(next, from, until, at, 6));
            let i = add_move(out, mv)?;
            out["aliases"][alias as usize] = json!({"bank": "own", "move": i});
        }
        Ok(())
    }
}

/// Whether a move guards (posture bit 2 standing, 1 crouching: 0x22, 0x11).
fn guards(f: &Fields) -> bool {
    matches!(f.posture & 0x7F, 0x22 | 0x11)
}

/// The part a reaction goes on to by itself, before its end (a crumple's fall).
fn part(t2: &T2Set, r: Mv) -> Result<Option<Ent>> {
    let list = t2.entries(r)?;
    Ok(list.into_iter().find(|e| e.0 == 0x10 && e.2 == 0 && t2.gate(e.1) && !matches!(e.4, 0..=3)))
}

/// The list of one of the donor's common moves, without its END.
fn list_of(ctx: &Ctx, out: &Value, alias: usize) -> Vec<Value> {
    let r = &out["aliases"][alias];
    let Some(m) = ctx.common_t3.get(int(&r["move"]) as usize).filter(|_| r["bank"] == "common") else { return vec![] };
    let from = int(&m["cancel_start"]) as usize;
    ctx.common_cancels.iter().skip(from).take_while(|c| c["kind"] != "end").cloned().collect()
}
