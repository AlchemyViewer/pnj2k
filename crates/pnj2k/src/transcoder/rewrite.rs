//! The headers a lenient transcode writes in place of those of a codestream
//! whose parse worked around damage to them.
//!
//! Each is made from what the parse took of the input, which is what a
//! decode of it reads: the image and its components (SIZ), each tile's
//! coding parameters (COD, COC, QCD, QCC, RGN and POC, of the main header
//! and of a tile whose own differ), its comments and registration offsets
//! (COM, CRG), and its tile-parts, in the order a decode reads them. So a
//! segment the parse skipped, a repeat it overrode, a bit or value it read
//! as another, a length it searched past, and tile-parts out of order,
//! missing or misnumbered, come out as the decode took them, in segments
//! that conform. A tile the codestream holds no tile-part of becomes a
//! tile-part of no packets, which decodes, as the missing tile does, to
//! the middle of each component's range.
//!
//! The headers are laid out as an input's would lie, in a buffer of their
//! own, so that the output is written from them by the same [`markers`]
//! code that writes it from an undamaged input's: its packets, packet
//! headers and pointer marker segments put in as before.
//!
//! [`markers`]: super::markers

use super::markers::{self, PartIn, Scan, Seg};
use crate::codestream::markers::{
    COC, COD, COM, CRG, PLM, PLT, POC, PPM, PPT, QCC, QCD, RGN, SIZ, SOC, SOT, TLM,
};
use crate::codestream::{Codestream, CodingStyle, Poc, Quant, Siz};
use crate::tile::TileParams;
use crate::{Error, Progression};

/// The pointer marker segments of the input that the output keeps, made
/// again for its own packets: TLM, of its Stlm's ST, PLM, and the PLT of
/// each tile-part, by where its packet data begins. Found by a walk of
/// the input's segments by their lengths, which damage may stop: the
/// output then holds those found before it.
#[derive(Debug, Default)]
pub(super) struct Pointers {
    tlm: Option<u8>,
    plm: bool,
    plt: Vec<usize>,
}

/// The pointer marker segments of the codestream that starts at `start` in
/// `d`, walked into `scan`, which it takes again.
pub(super) fn pointers(d: &[u8], start: usize, scan: &mut Scan) -> Pointers {
    let mut p = Pointers::default();
    if markers::scan(d, start, scan).is_err() {
        return p;
    }
    for seg in &scan.main {
        match seg.marker {
            TLM if seg.at.len() > 5 => p.tlm = p.tlm.or(Some(d[seg.at.start + 5] >> 4 & 3)),
            PLM => p.plm = true,
            _ => {}
        }
    }
    for part in &scan.parts {
        if part.header.iter().any(|s| s.marker == PLT) {
            let sod = part.header.last().map_or(part.sot.end, |s| s.at.end);
            p.plt.push(sod + 2);
        }
    }
    p.plt.sort_unstable();
    p
}

/// What a tile of the output says in its first tile-part's header: the
/// tile's own parameters where they differ from the main header's, each
/// with its colour transform as the output writes it.
struct Own<'a> {
    coding: bool,
    quant: bool,
    rgn: Vec<(u16, u8)>,
    pocs: Option<&'a [Poc]>,
}

/// Lays out the output of the lenient transcode of `cs`, whose parse
/// worked around damage, into `buf` and `scan`, whose lists it takes again
/// (each segment's bytes in `buf`, as [`markers::scan`] finds an input's):
/// the main header, and a tile-part for each the parse read, each tile's
/// in the order a decode reads them, at the places the codestream holds
/// that tile's tile-parts, so that each tile's come in the order of their
/// index; then one of no packets for each tile the codestream holds no
/// tile-part of. `mct` says, for each tile, whether the output's colour
/// transform joins its components, and `main_mct` whether the main
/// header's does; `cprl`, for each tile, whether it takes CPRL alone, its
/// progression one its sampling does not allow. Gives in `by_tile` each
/// output tile-part's tile and index, and whether a tile the codestream
/// holds no tile-part of was written.
///
/// # Errors
///
/// [`Error::Unsupported`] for a tile of more progressions than a POC marker
/// segment holds, and for comments or registration offsets longer than one
/// holds; [`Error::OutOfMemory`] where the system refuses the room.
#[expect(
    clippy::too_many_arguments,
    reason = "the codestream, what the output changes of it, and the buffers it fills"
)]
pub(super) fn lay_out(
    cs: &Codestream,
    mct: &[bool],
    main_mct: bool,
    cprl: &[bool],
    pointers: &Pointers,
    buf: &mut Vec<u8>,
    scan: &mut Scan,
    by_tile: &mut Vec<(u16, usize)>,
) -> Result<bool, Error> {
    buf.clear();
    scan.main.clear();
    by_tile.clear();
    let siz = &cs.siz;
    let wide = siz.components.len() > 256;
    let main = &cs.main_params;

    // The main header.
    buf.try_reserve(1024)?;
    buf.extend_from_slice(&SOC.to_be_bytes());
    scan.main.push(Seg {
        marker: SOC,
        at: 0..2,
    });
    let mut body = Vec::new();
    siz_body(siz, &mut body);
    seg(buf, &mut scan.main, SIZ, &body);
    for (marker, body) in coding(main, None, main_mct, wide)? {
        seg(buf, &mut scan.main, marker, &body);
    }
    let volumes = usize::try_from(cs.limits.max_progression_volumes).unwrap_or(usize::MAX);
    let walked = |pocs: &'_ [Poc]| -> usize { pocs.len().min(volumes) };
    if !main.pocs.is_empty()
        && let Some(body) = poc_body(&main.pocs[..walked(&main.pocs)], siz, wide)?
    {
        seg(buf, &mut scan.main, POC, &body);
    }
    let registration = cs.registration();
    if !registration.is_empty() {
        body.clear();
        for &(x, y) in registration {
            body.extend_from_slice(&x.to_be_bytes());
            body.extend_from_slice(&y.to_be_bytes());
        }
        if body.len() > usize::from(u16::MAX) - 2 {
            return Err(Error::Unsupported(
                "registration offsets longer than a CRG marker segment holds",
            ));
        }
        seg(buf, &mut scan.main, CRG, &body);
    }
    // A comment of no bytes, which T.800 Table A.43 does not allow (Lcom
    // from 5), says nothing, and goes.
    for comment in cs.comments().iter().filter(|c| !c.data.is_empty()) {
        body.clear();
        // Rcom other than 0 and 1 is reserved (T.800 Table A.44): its bytes
        // are written as of general use, which they read as.
        let rcom = if comment.registration > 1 {
            0
        } else {
            comment.registration
        };
        body.extend_from_slice(&rcom.to_be_bytes());
        body.extend_from_slice(&comment.data);
        if body.len() > usize::from(u16::MAX) - 2 {
            return Err(Error::Unsupported(
                "a comment longer than a COM marker segment holds",
            ));
        }
        seg(buf, &mut scan.main, COM, &body);
    }
    // The pointer segments and packed headers, which the output's writer
    // makes again from its packets: here, a place for each.
    if let Some(st) = pointers.tlm {
        seg(buf, &mut scan.main, TLM, &[0, st << 4 | 1 << 6]);
    }
    if pointers.plm {
        seg(buf, &mut scan.main, PLM, &[0]);
    }
    if !cs.ppm.is_empty() {
        seg(buf, &mut scan.main, PPM, &[0]);
    }

    // The tile-parts, in the codestream's order, each tile's taking its
    // places in the order a decode reads them.
    let mut places: Vec<(usize, u16)> = Vec::new();
    for (t, tile) in cs.tiles.iter().enumerate() {
        if let Some(tile) = tile.as_deref() {
            for &i in &tile.parts {
                places.push((cs.tile_parts[i as usize].data_start, t as u16));
            }
        }
    }
    places.sort_unstable();
    let missing: Vec<u16> = (0..siz.tiles())
        .filter(|&t| {
            cs.tiles[t as usize]
                .as_deref()
                .is_none_or(|tile| tile.parts.is_empty())
        })
        .map(|t| t as u16)
        .collect();
    // A tile of more tile-parts than T.800 Table A.5 numbers, 255, has the
    // packets of those past the 255th in its 255th.
    let mut seen = vec![(0usize, 0usize); siz.tiles() as usize];
    let tiles = places
        .iter()
        .map(|&(_, t)| t)
        .chain(missing.iter().copied());
    let mut out = 0;
    for t in tiles {
        let (k, last) = seen[usize::from(t)];
        if k >= MOST_PARTS {
            seen[usize::from(t)].0 += 1;
            by_tile.push((t, last));
            continue;
        }
        seen[usize::from(t)] = (k + 1, out);
        if scan.parts.len() == out {
            scan.parts.push(PartIn::default());
        }
        let part = &mut scan.parts[out];
        part.header.clear();
        part.tile = t;
        part.counted = true;
        let at = buf.len();
        buf.extend_from_slice(&SOT.to_be_bytes());
        buf.extend_from_slice(&[0, 10]);
        buf.extend_from_slice(&t.to_be_bytes());
        buf.extend_from_slice(&[0; 6]);
        part.sot = at..buf.len();
        let tile = cs.tiles[usize::from(t)].as_deref();
        if k == 0 {
            let p = cs.tile_params(u32::from(t));
            let own = own(p, main, mct[usize::from(t)], main_mct, volumes);
            if own.coding || own.quant {
                for (marker, body) in coding(p, Some(&own), mct[usize::from(t)], wide)? {
                    seg(buf, &mut part.header, marker, &body);
                }
            }
            if !own.rgn.is_empty() {
                for &(c, shift) in &own.rgn {
                    body.clear();
                    component(c, wide, &mut body);
                    body.extend_from_slice(&[0, shift]);
                    seg(buf, &mut part.header, RGN, &body);
                }
            }
            // A tile whose progression its sampling does not allow takes
            // CPRL alone, which allows any (B.12.1.5): one volume of every
            // packet, which sets the main header's progressions aside.
            let all = [Poc {
                res_start: 0,
                comp_start: 0,
                layer_end: p.layers,
                res_end: 33,
                comp_end: siz.components.len() as u16,
                progression: Progression::Cprl,
                part: 0,
            }];
            let pocs = if cprl[usize::from(t)] {
                Some(&all[..])
            } else {
                own.pocs
            };
            if let Some(pocs) = pocs
                && let Some(body) = poc_body(pocs, siz, wide)?
            {
                seg(buf, &mut part.header, POC, &body);
            }
        }
        let start = tile
            .and_then(|tile| tile.parts.get(k))
            .map(|&i| cs.tile_parts[i as usize].data_start);
        if start.is_some_and(|s| pointers.plt.binary_search(&s).is_ok()) {
            seg(buf, &mut part.header, PLT, &[0]);
        }
        // A tile whose packet headers PPT holds: the writer puts its series
        // in, and Ccap15 says the codestream is not homogeneous (T.814
        // A.3.5), as it does of the input's PPT.
        if tile.is_some_and(|tile| !tile.ppt.is_empty()) {
            seg(buf, &mut part.header, PPT, &[0]);
        }
        by_tile.push((t, out));
        out += 1;
    }
    scan.parts.truncate(out);
    by_tile.sort_unstable();
    Ok(!missing.is_empty())
}

/// The most tile-parts a tile has (T.800 Table A.5: TPsot 0 to 254).
const MOST_PARTS: usize = 255;

/// What tile parameters `p` say that the main header's, `main`, do not,
/// with the colour transform each takes in the output, `mct` and
/// `main_mct`: COD and COC where a coding style differs (A.6.1 and A.6.2
/// give the tile's COD over every main header COC), QCD and QCC where a
/// quantisation does (likewise), an RGN for each component whose shift
/// does, and the progressions where they do, which replace the main
/// header's for the tile: of each, those a decode walks, the first
/// `volumes` the codestream's limits allow
/// ([`Limits::max_progression_volumes`](crate::Limits::max_progression_volumes)),
/// so that a decode of the output walks the same with no warning.
fn own<'a>(
    p: &'a TileParams,
    main: &TileParams,
    mct: bool,
    main_mct: bool,
    volumes: usize,
) -> Own<'a> {
    let n = p.comps.len();
    let coding = p.progression != main.progression
        || p.layers != main.layers
        || p.sop != main.sop
        || p.eph != main.eph
        || mct != main_mct
        || (0..n).any(|c| p.comps[c].style != main.comps[c].style);
    let quant = (0..n).any(|c| p.comps[c].quant != main.comps[c].quant);
    let shift = |p: &TileParams, c: usize| super::region_shift(&p.comps[c]);
    let rgn = (0..n)
        .filter(|&c| shift(p, c) != shift(main, c))
        .map(|c| (c as u16, shift(p, c)))
        .collect();
    // Of each, the progressions a decode walks, as the limits let it.
    let walked = |pocs: &'a [Poc]| &pocs[..pocs.len().min(volumes)];
    let (mine, theirs) = (walked(&p.pocs), &main.pocs[..main.pocs.len().min(volumes)]);
    let pocs = (mine != theirs).then_some(mine);
    Own {
        coding,
        quant,
        rgn,
        pocs,
    }
}

/// The COD and COC, QCD and QCC, and for the main header (`own` `None`)
/// RGN marker segments of tile parameters `p`, each a marker and its body:
/// COD and QCD of component 0's, and COC and QCC of each component whose
/// differ; of a tile, only the coding style or the quantisation that `own`
/// says differs. `mct` is the colour transform written; `wide` whether
/// components take two bytes.
fn coding(
    p: &TileParams,
    own: Option<&Own<'_>>,
    mct: bool,
    wide: bool,
) -> Result<Vec<(u16, Vec<u8>)>, Error> {
    let mut out = Vec::new();
    let n = p.comps.len();
    let first = &p.comps[0];
    if own.is_none_or(|o| o.coding) {
        let style = &first.style;
        let mut body = vec![scod(style) | u8::from(p.sop) << 1 | u8::from(p.eph) << 2];
        body.push(progression_byte(p.progression));
        body.extend_from_slice(&p.layers.to_be_bytes());
        body.push(u8::from(mct));
        spcod(style, &mut body);
        out.push((COD, body));
        for c in 1..n {
            let style = &p.comps[c].style;
            if *style != first.style {
                let mut body = Vec::new();
                component(c as u16, wide, &mut body);
                body.push(scod(style));
                spcod(style, &mut body);
                out.push((COC, body));
            }
        }
    }
    if own.is_none_or(|o| o.quant) {
        let mut body = Vec::new();
        sqcd(&first.quant, &mut body);
        out.push((QCD, body));
        for c in 1..n {
            let quant = &p.comps[c].quant;
            if **quant != *first.quant {
                let mut body = Vec::new();
                component(c as u16, wide, &mut body);
                sqcd(quant, &mut body);
                out.push((QCC, body));
            }
        }
    }
    if own.is_none() {
        for c in 0..n {
            let shift = super::region_shift(&p.comps[c]);
            if shift > 0 {
                let mut body = Vec::new();
                component(c as u16, wide, &mut body);
                body.extend_from_slice(&[0, shift]);
                out.push((RGN, body));
            }
        }
    }
    if out
        .iter()
        .any(|(_, body)| body.len() > usize::from(u16::MAX) - 2)
    {
        return Err(Error::Unsupported(
            "a coding style or quantisation longer than a marker segment holds",
        ));
    }
    Ok(out)
}

/// Puts a marker segment of `marker` and `body` at the end of `buf`, and
/// notes where in `list`.
fn seg(buf: &mut Vec<u8>, list: &mut Vec<Seg>, marker: u16, body: &[u8]) {
    let at = buf.len();
    buf.extend_from_slice(&marker.to_be_bytes());
    buf.extend_from_slice(&(body.len() as u16 + 2).to_be_bytes());
    buf.extend_from_slice(body);
    list.push(Seg {
        marker,
        at: at..buf.len(),
    });
}

/// SIZ's body (T.800 A.5.1): the image, its tiles and its components as the
/// parse took them, Rsiz as the input gives it, which the output's writer
/// changes.
fn siz_body(siz: &Siz, body: &mut Vec<u8>) {
    body.clear();
    body.extend_from_slice(&siz.rsiz.to_be_bytes());
    for v in [
        siz.x1, siz.y1, siz.x0, siz.y0, siz.tw, siz.th, siz.tx0, siz.ty0,
    ] {
        body.extend_from_slice(&v.to_be_bytes());
    }
    body.extend_from_slice(&(siz.components.len() as u16).to_be_bytes());
    for c in &siz.components {
        body.push((c.precision - 1) | u8::from(c.signed) << 7);
        body.push(c.dx);
        body.push(c.dy);
    }
}

/// A component index, in one byte or, where `wide`, two (T.800 A.6.2).
fn component(c: u16, wide: bool, body: &mut Vec<u8>) {
    if wide {
        body.extend_from_slice(&c.to_be_bytes());
    } else {
        body.push(c as u8);
    }
}

/// Scod's or Scoc's precinct flag: whether `style` gives a precinct size
/// other than the largest, 2^15 a side, which no size given means.
fn scod(style: &CodingStyle) -> u8 {
    let given = &style.precincts[..=usize::from(style.levels)];
    u8::from(given.iter().any(|&p| p != 0xFF))
}

/// SPcod's or SPcoc's bytes (T.800 Table A.15): the input's code-block
/// style, which the output's writer makes HT's, and each resolution's
/// precinct size where [`scod`] says.
fn spcod(style: &CodingStyle, body: &mut Vec<u8>) {
    body.extend_from_slice(&[
        style.levels,
        style.xcb - 2,
        style.ycb - 2,
        style.block_style,
        u8::from(style.reversible),
    ]);
    if scod(style) != 0 {
        body.extend_from_slice(&style.precincts[..=usize::from(style.levels)]);
    }
}

/// Sqcd or Sqcc, and its steps (T.800 Tables A.27 to A.30).
fn sqcd(quant: &Quant, body: &mut Vec<u8>) {
    body.push(quant.style | quant.guard_bits << 5);
    for &(e, m) in &quant.steps {
        if quant.style == 0 {
            body.push(e << 3);
        } else {
            body.extend_from_slice(&(u16::from(e) << 11 | m).to_be_bytes());
        }
    }
}

/// The progression order's byte (T.800 Table A.16).
fn progression_byte(p: Progression) -> u8 {
    match p {
        Progression::Lrcp => 0,
        Progression::Rlcp => 1,
        Progression::Rpcl => 2,
        Progression::Pcrl => 3,
        Progression::Cprl => 4,
    }
}

/// POC's body (T.800 A.6.6) for progressions `pocs`, as a decode walks
/// them: those whose bounds hold no packet, which Table A.32 does not
/// allow, left out, and ends past the last resolution or component taken
/// down to them, which walks them alike; `None` where none is left.
///
/// # Errors
///
/// [`Error::Unsupported`] for more than one POC marker segment holds.
fn poc_body(pocs: &[Poc], siz: &Siz, wide: bool) -> Result<Option<Vec<u8>>, Error> {
    let n = siz.components.len() as u16;
    let mut body = Vec::new();
    for poc in pocs {
        let res_end = poc.res_end.min(33);
        let comp_end = poc.comp_end.min(n);
        if poc.res_start > 32
            || res_end <= poc.res_start
            || comp_end <= poc.comp_start
            || poc.layer_end == 0
        {
            continue;
        }
        body.push(poc.res_start);
        component(poc.comp_start, wide, &mut body);
        body.extend_from_slice(&poc.layer_end.to_be_bytes());
        body.push(res_end);
        // A CEpoc of 256 is written as 0 in one byte (Table A.32).
        component(comp_end, wide, &mut body);
        body.push(progression_byte(poc.progression));
    }
    if body.len() > usize::from(u16::MAX) - 2 {
        return Err(Error::Unsupported(
            "a tile of more progressions than a POC marker segment holds",
        ));
    }
    Ok((!body.is_empty()).then_some(body))
}
