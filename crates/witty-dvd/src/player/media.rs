// SPDX-License-Identifier: AGPL-3.0-or-later
// Copyright (C) 2026 WittyWilla and contributors

//! Lays the disc's files out as a stream: file ranges become the byte ranges of the file that holds
//! them (the image, for a disc image), which is what the host's transcoder reads.

use std::collections::HashMap;
use std::sync::Arc;

use witty_disc_fs::{DiscFs, Place};
use witty_disc_session::{BoxError, Extent, Media, new_media};

use crate::open::FileExtent;

/// Placer turns ranges of disc files into ranges of the file the bytes lie in.
pub(crate) struct Placer {
    fs: Arc<dyn DiscFs>,
    places: HashMap<String, Arc<Place>>,
}

impl Placer {
    pub(crate) fn new(fs: Arc<dyn DiscFs>) -> Placer {
        Placer { fs, places: HashMap::new() }
    }

    fn place(&mut self, file: &str) -> Result<Arc<Place>, BoxError> {
        if let Some(p) = self.places.get(file) {
            return Ok(p.clone());
        }
        let p = Arc::new(self.fs.place(file)?);
        self.places.insert(file.to_string(), p.clone());
        Ok(p)
    }

    /// The extents of one part: each file range cut along the extents of its file. A range the
    /// disc doesn't record is a zero extent (offset -1), as `Extent::zeros` of the disc makes it.
    pub(crate) fn extents(&mut self, part: &[FileExtent]) -> Result<Vec<Extent>, BoxError> {
        let mut out: Vec<Extent> = Vec::new();
        for fe in part {
            if fe.length <= 0 {
                continue;
            }
            let place = self.place(&fe.file)?;
            let (want_from, want_to) = (fe.offset.max(0), fe.offset.max(0).saturating_add(fe.length));
            let mut pos = 0i64;
            let mut got = 0i64;
            for e in &place.extents {
                let (from, to) = (pos, pos.saturating_add(e.length.max(0)));
                pos = to;
                let (a, b) = (want_from.max(from), want_to.min(to));
                if b <= a {
                    continue;
                }
                let offset = if e.zero { -1 } else { e.offset + (a - from) };
                let piece = Extent { file: place.source.clone(), offset, length: b - a };
                got += piece.length;
                // Neighbours that continue each other are one range.
                match out.last_mut() {
                    Some(l) if l.file == piece.file && offset >= 0 && l.offset >= 0 && l.offset + l.length == offset => {
                        l.length += piece.length
                    }
                    Some(l) if l.file == piece.file && offset < 0 && l.offset < 0 => l.length += piece.length,
                    _ => out.push(piece),
                }
            }
            if got != fe.length {
                return Err(format!("part of {} isn't recorded on the disc", fe.file).into());
            }
        }
        Ok(out)
    }

    /// Lays parts of the disc out as one stream, each with its duration.
    pub(crate) fn media(&mut self, container: &str, token: &str, parts: &[Vec<FileExtent>], durations: &[f64]) -> Result<Media, BoxError> {
        let mut conv = Vec::with_capacity(parts.len());
        for p in parts {
            conv.push(self.extents(p)?);
        }
        Ok(new_media(container, token, &conv, durations))
    }
}
