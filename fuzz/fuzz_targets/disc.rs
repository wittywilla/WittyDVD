// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! A whole disc held in memory: opened, ranked, its menus and subtitles read and played a few
//! steps. The input is records over one of the seed discs.
//!
//! File numbers: 0 VIDEO_TS.IFO, 1 VIDEO_TS.BUP, 2 VIDEO_TS.VOB, and for title set n: 4n
//! VTS_nn_0.IFO, 4n+1 its BUP, 4n+2 VTS_nn_0.VOB, 4n+3 VTS_nn_1.VOB. A second byte with its low
//! bit set writes what goes to an IFO to its BUP too, so that the damage can't be repaired.

#![no_main]

use std::{io, sync::Arc};

use libfuzzer_sys::fuzz_target;
use witty_disc_fs::Image;
use witty_dvd::{
    Domain, DvdError, FileExtent, MenuScanOptions, Nav, NavOptions, Opened, Source, SourceError, Space, open_source,
};
use witty_dvd_fuzz::{Files, SECTOR, Sparse};

const BASES: &[&[u8]] = &[
    include_bytes!("../seeds/disc/movie"),
    include_bytes!("../seeds/disc/tv"),
    include_bytes!("../seeds/disc/angles"),
    include_bytes!("../seeds/disc/guarded"),
    include_bytes!("../seeds/disc/menus"),
];

fn name(file: u8) -> String {
    match (file / 4, file % 4) {
        (0, 0) => "VIDEO_TS.IFO".into(),
        (0, 1) => "VIDEO_TS.BUP".into(),
        (0, _) => "VIDEO_TS.VOB".into(),
        (n, 0) => format!("VTS_{n:02}_0.IFO"),
        (n, 1) => format!("VTS_{n:02}_0.BUP"),
        (n, 2) => format!("VTS_{n:02}_0.VOB"),
        (n, _) => format!("VTS_{n:02}_1.VOB"),
    }
}

struct Memory(Vec<(String, Arc<Sparse>)>);

impl Memory {
    fn get(&self, name: &str) -> Option<&Arc<Sparse>> {
        self.0.iter().find(|(n, _)| n == name).map(|(_, f)| f)
    }
}

impl Source for Memory {
    fn read_ifo(&self, name: &str) -> Result<Vec<u8>, SourceError> {
        self.get(name).map(|f| f.bytes(1 << 20)).ok_or_else(|| SourceError::new("no such file"))
    }

    fn vob_extents(&self, sp: Space) -> Result<Vec<FileExtent>, DvdError> {
        let name = match sp.domain {
            Domain::Vmgm => "VIDEO_TS.VOB".to_string(),
            Domain::Vtsm => format!("VTS_{:02}_0.VOB", sp.vts),
            _ => format!("VTS_{:02}_1.VOB", sp.vts),
        };
        Ok(self.get(&name).map(|f| FileExtent { file: name.clone(), offset: 0, length: f.size() as i64 }).into_iter().collect())
    }

    fn open_file(&self, name: &str) -> io::Result<Arc<dyn Image>> {
        let f = self.get(name).ok_or(io::ErrorKind::NotFound)?;
        Ok(f.clone())
    }

    fn close(&self) -> io::Result<()> {
        Ok(())
    }

    fn describe(&self) -> String {
        "fuzz".into()
    }
}

fuzz_target!(|data: &[u8]| {
    let Some((&base, rest)) = data.split_first() else {
        return;
    };
    let Some((&flags, records)) = rest.split_first() else {
        return;
    };
    let input = [&[base][..], records].concat();
    let files = Files::from_input(&input, BASES, |f| (flags & 1 != 0 && f % 4 == 0).then_some(f + 1));
    let source = Memory(files.0.into_iter().map(|(n, f)| (name(n), Arc::new(f))).collect());
    let Ok(o) = open_source(Arc::new(source), "fuzz", "folder") else {
        return;
    };
    look(&o);
});

fn look(o: &Opened) {
    let titles = o.disc.titles();
    let _ = o.analyze().explain();
    for t in titles.iter().take(3) {
        let _ = o.title(t.number);
    }
    // Menus: the video manager's and the first title set's.
    let vmg = o.disc.vmg.as_ref().map(|v| (Space { domain: Domain::Vmgm, vts: 0 }, &v.menus));
    let vts = o.disc.vts.iter().next().map(|(&n, v)| (Space { domain: Domain::Vtsm, vts: n }, &v.menus));
    for (space, menus) in vmg.into_iter().chain(vts) {
        for pgc in menus.iter().flat_map(|u| &u.pgcs).filter_map(|e| e.pgc.as_ref()).take(3) {
            if let Some(c) = pgc.cells.first() {
                let options = MenuScanOptions { palette: pgc.palette, max_hops: 16, ..Default::default() };
                let _ = o.menu(space, c.first_sector, c.last_sector, &options);
            }
        }
    }
    // The cells of the first title: where they lie, their subtitles and their runs.
    if let Some(t) = titles.first()
        && let Some(v) = o.disc.vts.get(&t.vts)
    {
        let space = Space { domain: Domain::Vts, vts: t.vts };
        for c in v.pgcs.iter().filter_map(|e| e.pgc.as_ref()).flat_map(|p| &p.cells).take(2) {
            let _ = o.cell_extents(space, c);
            let _ = o.cell_subpictures(space, c);
        }
    }
    let mut nav = Nav::new(o.disc.clone(), NavOptions::default());
    nav.start();
    for _ in 0..6 {
        nav.cell_ended();
    }
    nav.next_chapter();
    nav.menu_key("root");
    nav.press_button(1, None);
    nav.go_up();
    nav.resume();
    nav.play_title(1, 1);
    nav.prev_chapter();
}
