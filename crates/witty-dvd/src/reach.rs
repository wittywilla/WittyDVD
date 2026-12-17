// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! A static reading of the disc's commands (Go: `reach.go`): which titles can the disc's own
//! program get to at all, starting from first play?
//!
//! Nothing is run. Every command of every program chain is decoded, its compare is ignored and its
//! link or jump becomes an edge, so the answer takes in every path any register values could choose.
//! That makes it sound in one direction: a title this search can't reach is a title no player would
//! ever show. The other direction needs the menus' button commands, which live in the menu VOB's NAV
//! packs and not in the IFO; without them (`ButtonCommand`) a title can look unreachable only because
//! a button names it, so "unreachable" is only ever said when the buttons were read.

use std::collections::{BTreeMap, HashMap, VecDeque};

use serde::{Deserialize, Serialize};

use crate::heuristics::global_title_of;
use crate::ifo::*;
use crate::nav::next_title_pgc;
use crate::vm::*;

/// ButtonCommand is the command of one menu button, with the program chain whose cell shows it.
/// In JSON the domain is its number (0 first play, 1 VMGM, 2 VTSM, 3 VTS) and the command a list of
/// its 8 bytes, as Go wrote them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ButtonCommand {
    /// DomainVMGM or DomainVTSM
    #[serde(with = "domain_number")]
    pub domain: Domain,
    /// 0 for the VMGM
    pub vts: i64,
    /// Language unit, 0-based
    pub unit: i64,
    /// The program chain number.
    pub pgcn: i64,
    /// The command.
    #[serde(with = "command_bytes")]
    pub cmd: Command,
}

mod domain_number {
    use super::Domain;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(d: &Domain, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_i64(match d {
            Domain::Fp => 0,
            Domain::Vmgm => 1,
            Domain::Vtsm => 2,
            Domain::Vts => 3,
        })
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Domain, D::Error> {
        Ok(match i64::deserialize(d)? {
            1 => Domain::Vmgm,
            2 => Domain::Vtsm,
            3 => Domain::Vts,
            _ => Domain::Fp,
        })
    }
}

mod command_bytes {
    use super::Command;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(c: &Command, s: S) -> Result<S::Ok, S::Error> {
        c.0.serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Command, D::Error> {
        Ok(Command(<[u8; 8]>::deserialize(d)?))
    }
}

/// One program chain of the search.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct PgcNode {
    dom: Domain,
    vts: i64,
    unit: i64,
    pgcn: i64,
}

/// Reach is what the search found.
#[derive(Clone, Debug, Default)]
pub struct Reach {
    /// Per reachable title, how many program chains lie between first play and it.
    pub depth: BTreeMap<i64, i64>,
    /// Counts the jump commands in first play, the menus and their buttons that name each title
    /// outright.
    pub direct: BTreeMap<i64, i64>,
    /// The first title the first menu on the way jumps to: on most discs, what its first button
    /// ("Play") does.
    pub first_jump: i64,
    /// How many program chains were read.
    pub nodes: i64,
    /// False when the search ran out of its budget: what it didn't reach may still be reachable.
    pub complete: bool,
}

/// Bounds the walks through chapter tables the search makes.
pub const MAX_REACH_WORK: i64 = 4_000_000;

/// Bounds the search: every program chain of a disc is a node, and a disc's budget is
/// `MAX_DISC_PGCS` of them.
pub const MAX_REACH_NODES: i64 = 2 * MAX_DISC_PGCS;

struct Search<'a> {
    d: &'a Disc,
    vmg: &'a VMG,
    r: Reach,
    work: i64,
    depth: HashMap<PgcNode, i64>,
    queue: VecDeque<PgcNode>,
}

impl<'a> Search<'a> {
    fn push(&mut self, n: PgcNode, dep: i64) {
        if self.depth.contains_key(&n) {
            return;
        }
        if self.depth.len() as i64 >= MAX_REACH_NODES {
            self.r.complete = false;
            return;
        }
        self.depth.insert(n, dep);
        self.queue.push_back(n);
    }

    fn menus(&mut self, dom: Domain, vts: i64, typ: i64, dep: i64) {
        let d = self.d;
        let units: &'a [LangUnit] = if dom == Domain::Vtsm {
            match d.vts.get(&vts) {
                Some(v) => &v.menus,
                None => return,
            }
        } else {
            &self.vmg.menus
        };
        for (u, lu) in units.iter().enumerate() {
            for (i, e) in lu.pgcs.iter().enumerate() {
                if e.entry && (typ == 0 || e.menu_type == typ) {
                    self.push(PgcNode { dom, vts, unit: u as i64, pgcn: i as i64 + 1 }, dep);
                }
            }
        }
    }

    fn title(&mut self, ttn: i64, dep: i64) {
        let d = self.d;
        if ttn < 1 || ttn > self.vmg.titles.len() as i64 {
            return;
        }
        self.r.depth.entry(ttn).or_insert(dep);
        let t = &self.vmg.titles[(ttn - 1) as usize];
        let Some(v) = d.vts.get(&t.vts) else { return };
        if t.vts_title >= 1 && t.vts_title <= v.ptt.len() as i64 {
            for x in &v.ptt[(t.vts_title - 1) as usize] {
                self.push(PgcNode { dom: Domain::Vts, vts: t.vts, unit: 0, pgcn: x.pgcn }, dep);
            }
        }
        for (i, e) in v.pgcs.iter().enumerate() {
            if e.entry && e.title_number == t.vts_title {
                self.push(PgcNode { dom: Domain::Vts, vts: t.vts, unit: 0, pgcn: i as i64 + 1 }, dep);
            }
        }
        // The viewer's MENU key, while it plays.
        self.menus(Domain::Vtsm, t.vts, 0, dep + 1);
    }

    fn vts_title(&mut self, vts: i64, vts_ttn: i64, dep: i64) {
        let g = global_title_of(self.d, vts, vts_ttn);
        if g != 0 {
            self.title(g, dep);
        }
    }
}

fn pgc_of<'a>(d: &'a Disc, vmg: &'a VMG, n: PgcNode) -> Option<&'a PGC> {
    let list: &[PGCEntry] = match n.dom {
        Domain::Fp => return vmg.first_play.as_ref(),
        Domain::Vmgm => vmg.menus.get(n.unit as usize).map_or(&[][..], |u| &u.pgcs[..]),
        Domain::Vtsm => d.vts.get(&n.vts).and_then(|v| v.menus.get(n.unit as usize)).map_or(&[][..], |u| &u.pgcs[..]),
        Domain::Vts => d.vts.get(&n.vts).map_or(&[][..], |v| &v.pgcs[..]),
    };
    if n.pgcn < 1 || n.pgcn > list.len() as i64 {
        return None;
    }
    list[(n.pgcn - 1) as usize].pgc.as_deref()
}

impl Disc {
    /// Which titles the disc's own commands can get to from first play, by a static reading of
    /// every command (see the module comment). `buttons` are the menus' button commands, when read.
    pub fn reachable(&self, buttons: &[ButtonCommand]) -> Reach {
        let r = Reach { complete: true, ..Default::default() };
        let Some(vmg) = self.vmg.as_ref() else { return r };
        // Title sets in order, so that the search is the same every time.
        let sets: Vec<i64> = (1..=MAX_TITLE_SETS).filter(|n| self.vts.contains_key(n)).collect();
        let mut by_node: HashMap<PgcNode, Vec<Command>> = HashMap::new();
        for b in buttons {
            by_node.entry(PgcNode { dom: b.domain, vts: b.vts, unit: b.unit, pgcn: b.pgcn }).or_default().push(b.cmd);
        }
        // Which titles a title-domain chain belongs to.
        let mut owners: HashMap<(i64, i64), Vec<i64>> = HashMap::new();
        for t in &vmg.titles {
            let Some(v) = self.vts.get(&t.vts) else { continue };
            let mut add = |pgcn: i64| {
                let o = owners.entry((t.vts, pgcn)).or_default();
                if !o.contains(&t.number) {
                    o.push(t.number);
                }
            };
            if t.vts_title >= 1 && t.vts_title <= v.ptt.len() as i64 {
                for x in &v.ptt[(t.vts_title - 1) as usize] {
                    add(x.pgcn);
                }
            }
            for (i, e) in v.pgcs.iter().enumerate() {
                if e.entry && e.title_number == t.vts_title {
                    add(i as i64 + 1);
                }
            }
        }
        let mut s = Search { d: self, vmg, r, work: MAX_REACH_WORK, depth: HashMap::new(), queue: VecDeque::new() };
        if vmg.first_play.is_some() {
            s.push(PgcNode { dom: Domain::Fp, vts: 0, unit: 0, pgcn: 0 }, 0);
        } else {
            s.title(1, 0);
        }
        // The viewer's TITLE key works from anywhere.
        s.menus(Domain::Vmgm, 0, 0, 1);
        while let Some(n) = s.queue.pop_front() {
            let Some(p) = pgc_of(self, vmg, n) else { continue };
            s.r.nodes += 1;
            let dep = s.depth[&n];
            if n.dom == Domain::Vts
                && let Some(list) = owners.get(&(n.vts, n.pgcn))
            {
                for &ttn in list {
                    if !s.r.depth.contains_key(&ttn) {
                        s.title(ttn, dep);
                    }
                }
            }
            let same = |s: &mut Search, pgcn: i64| {
                if pgcn != 0 && n.dom != Domain::Fp {
                    s.push(PgcNode { dom: n.dom, vts: n.vts, unit: n.unit, pgcn }, dep + 1);
                }
            };
            let menu = matches!(n.dom, Domain::Fp | Domain::Vmgm | Domain::Vtsm);
            let mut saw_jump = false;
            let extra = by_node.get(&n).map_or(&[][..], |v| &v[..]);
            for list in [&p.pre[..], &p.post[..], &p.cell_cmds[..], extra] {
                for &c in list {
                    let inn = decode_cached(c);
                    if !inn.invalid.is_empty() {
                        continue;
                    }
                    if let Some(l) = &inn.link {
                        match l.op {
                            LinkOp::Pgcn => same(&mut s, l.n),
                            LinkOp::NextPgc => same(&mut s, p.next_pgcn),
                            LinkOp::PrevPgc => same(&mut s, p.prev_pgcn),
                            LinkOp::GoUpPgc => same(&mut s, p.go_up_pgcn),
                            // LinkPTTN is within the title: its chains are already nodes.
                            _ => {}
                        }
                    }
                    let Some(j) = &inn.jump else { continue };
                    match j.op {
                        JumpOp::JumpTt => {
                            s.title(j.ttn, dep + 1);
                            if menu {
                                *s.r.direct.entry(j.ttn).or_insert(0) += 1;
                                if !saw_jump && s.r.first_jump == 0 && n.dom != Domain::Fp {
                                    s.r.first_jump = j.ttn;
                                }
                                saw_jump = true;
                            }
                        }
                        JumpOp::JumpVtsTt | JumpOp::JumpVtsPtt => {
                            // From first play or the VMGM the title set is whichever was last
                            // played, which a static reading can't know.
                            if n.vts != 0 {
                                s.vts_title(n.vts, j.ttn, dep + 1);
                                if menu {
                                    let g = global_title_of(self, n.vts, j.ttn);
                                    if g != 0 {
                                        *s.r.direct.entry(g).or_insert(0) += 1;
                                    }
                                }
                            } else {
                                for &vts in &sets {
                                    s.vts_title(vts, j.ttn, dep + 1);
                                }
                            }
                        }
                        JumpOp::JumpSs | JumpOp::CallSs => {
                            if j.domain == Domain::Fp {
                                s.push(PgcNode { dom: Domain::Fp, vts: 0, unit: 0, pgcn: 0 }, dep + 1);
                            } else if j.domain == Domain::Vmgm && j.has_pgcn {
                                for u in 0..vmg.menus.len() {
                                    s.push(PgcNode { dom: Domain::Vmgm, vts: 0, unit: u as i64, pgcn: j.pgcn }, dep + 1);
                                }
                            } else if j.domain == Domain::Vmgm {
                                s.menus(Domain::Vmgm, 0, j.menu, dep + 1);
                            } else {
                                let vts = if j.vts == 0 { n.vts } else { j.vts };
                                if vts != 0 {
                                    s.menus(Domain::Vtsm, vts, j.menu, dep + 1);
                                    if j.ttn != 0 {
                                        s.vts_title(vts, j.ttn, dep + 1);
                                    }
                                } else {
                                    for &k in &sets {
                                        s.menus(Domain::Vtsm, k, j.menu, dep + 1);
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            // What happens when the chain simply ends, if it can.
            if !falls_through(&p.pre) || !falls_through(&p.post) {
                continue;
            }
            match n.dom {
                Domain::Fp => s.title(1, dep + 1),
                Domain::Vts => {
                    same(&mut s, p.next_pgcn);
                    if p.next_pgcn != 0 {
                        continue;
                    }
                    // Without a next link the title goes on with the next chain its chapter table
                    // names: a walk through that table.
                    let Some(list) = owners.get(&(n.vts, n.pgcn)) else { continue };
                    let v = self.vts.get(&n.vts);
                    for &ttn in list {
                        let Some(t) = vmg.titles.get((ttn - 1).max(0) as usize) else { continue };
                        if let Some(v) = v
                            && t.vts_title >= 1
                            && t.vts_title <= v.ptt.len() as i64
                        {
                            s.work -= v.ptt[(t.vts_title - 1) as usize].len() as i64;
                        }
                        if s.work < 0 {
                            s.r.complete = false;
                            break;
                        }
                        let next = next_title_pgc(v, t.vts_title, n.pgcn);
                        same(&mut s, next);
                    }
                }
                _ => {}
            }
        }
        s.r
    }
}

/// Says a command list can run off its end: it has no command that always jumps away. A list with
/// a Goto is taken to fall through, since the Goto may step over anything.
pub fn falls_through(cmds: &[Command]) -> bool {
    if cmds.iter().any(|&c| decode_cached(c).sp == SpecialOp::Goto) {
        return true;
    }
    for &c in cmds {
        let inn = decode_cached(c);
        if !inn.invalid.is_empty() {
            return false; // the VM stops here
        }
        if inn.sp == SpecialOp::Break && inn.cmp == CmpOp::None {
            return true;
        }
        if inn.cmp != CmpOp::None {
            continue;
        }
        if inn.jump.is_some() {
            return false;
        }
        if let Some(l) = &inn.link {
            return !matches!(l.op, LinkOp::Pgcn | LinkOp::NextPgc | LinkOp::PrevPgc | LinkOp::GoUpPgc | LinkOp::TopPgc | LinkOp::Rsm);
            // (otherwise a link inside the chain: it plays on to its end)
        }
    }
    true
}
