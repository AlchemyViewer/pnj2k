//! A decoder of HT code-blocks written from T.814 clause 7 step by step,
//! which the tests hold both of the crate's HT decoders to.
//!
//! Each procedure the clause gives is a function or a method here, under
//! its own name, with its state variables as fields: the bit-stream
//! readers of 7.1.2 to 7.1.6, the MEL decoder of 7.3.3, the CxtVLC and
//! U-VLC decoding of 7.3.4 to 7.3.6, the predictors of 7.3.7, the MagSgn
//! values of 7.3.8, and the SigProp and MagRef passes of 7.4 and 7.5,
//! sample by sample in the orders the clause gives. A codeword is found
//! as decodeCxtVLC finds it, a bit more at a time until Annex C has an
//! entry of that context, bits and length. Nothing is shared with the
//! decoders: its Annex C tables are its own, written as the Recommendation
//! prints them ([`annex_c`]), which tests hold to be complete prefix codes
//! and to be the entries the decoders and the encoder take from
//! [`tables`](super::tables); and magnitudes are held in 128 bits, past
//! any T.814 allows.
//!
//! Where a procedure calls error() or reaches data the clause gives no
//! value, [`decode`] gives an [`Error`]. Where it calls error() on a
//! stuffed bit, which leaves the bits it reads as they would be without
//! it, it reads on and says so in its [`Decoded`], as the decoders do.

use std::sync::LazyLock;

use annex_c::{CXT_VLC_TABLE_0, CXT_VLC_TABLE_1};

mod annex_c;

/// What T.814 gives no value: where a procedure of clause 7 calls error()
/// for want of bits, or data breaks a "shall" that leaves a sample without
/// one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Error {
    /// The cleanup segment's length, Lcup, is not one 7.1.1 allows.
    CleanupLength,
    /// The suffix length its last two bytes give, Scup, is not one 7.1.1
    /// allows.
    SuffixLength,
    /// importMagSgnBit is asked for bits past the byte of 0xFF it puts
    /// after the MagSgn byte-stream (7.1.2).
    MagSgn,
    /// importVLCBit is asked for bits past the VLC byte-stream (7.1.4).
    Vlc,
    /// A padded sample, outside the block, is significant, where 7.2 and
    /// 7.3.2 have it 0.
    Padded,
    /// A sample has more MagSgn bits than 128 bits hold, where 7.3.2
    /// bounds magnitudes below 2^74.
    Wide,
}

/// What an HT set's passes decode to, T.814 7.6's inputs, a sample at a
/// time row after row.
#[derive(Clone, Debug)]
pub(super) struct Decoded {
    /// The magnitude the cleanup pass gives, mu.
    pub(super) magnitude: Vec<u128>,
    /// The sign, s: whether the sample is negative.
    pub(super) sign: Vec<bool>,
    /// Whether the SigProp or MagRef pass refined the sample, z.
    pub(super) refined: Vec<bool>,
    /// The bit it refined it by, r.
    pub(super) bit: Vec<bool>,
    /// The largest exponent bound, U_q, of a quad that has a significant
    /// sample.
    pub(super) widest_bound: u32,
    /// Whether importMagSgnBit took bits from a byte whose stuffed bit is
    /// set, where it calls error() (7.1.2).
    pub(super) magsgn_stuffing: bool,
    /// The same of importSigPropBit (7.1.5).
    pub(super) sigprop_stuffing: bool,
}

impl Decoded {
    /// The coefficients the crate's decoders hold of the set whose cleanup
    /// pass codes bit-plane `plane` of the block, counted from its lowest:
    /// each sample's magnitude at twice its value, with the half bit of the
    /// last bit-plane decoded (7.6's Nb), and whether it is negative. None
    /// where one is too wide for 64 bits.
    pub(super) fn coefficients(&self, plane: u32) -> Option<Vec<(u64, bool)>> {
        let mut held = Vec::with_capacity(self.magnitude.len());
        for i in 0..self.magnitude.len() {
            let mu = self.magnitude[i];
            // 7.6: the magnitude's bits down to the cleanup pass's plane,
            // and below it the refinement bit where there is one.
            let (value, at) = if self.refined[i] {
                (2 * mu + u128::from(self.bit[i]), plane - 1)
            } else {
                (mu, plane)
            };
            let m = if value == 0 {
                0
            } else {
                let doubled = value.checked_mul(2)?.checked_add(1)?;
                if 128 - doubled.leading_zeros() + at > 64 {
                    return None;
                }
                u64::try_from(doubled << at).ok()?
            };
            held.push((m, m != 0 && self.sign[i]));
        }
        Some(held)
    }
}

/// The HT cleanup segment, Dcup, its length Lcup and the length of its
/// MagSgn byte-stream, Pcup (7.1.1).
struct Cleanup<'a> {
    d: &'a [u8],
    lcup: usize,
    pcup: usize,
}

impl Cleanup<'_> {
    /// Procedure modDcup: byte `pos`, with the bits that held Scup set.
    fn mod_dcup(&self, pos: usize) -> u32 {
        if pos == self.lcup - 1 {
            0xFF
        } else if pos == self.lcup - 2 {
            u32::from(self.d[pos] | 0x0F)
        } else {
            u32::from(self.d[pos])
        }
    }
}

/// The MagSgn bit-stream's state (7.1.2, initMS).
#[derive(Default)]
struct MagSgn {
    pos: usize,
    bits: u32,
    tmp: u32,
    last: u32,
    /// Whether error() was called on a stuffed bit.
    stuffing: bool,
}

impl MagSgn {
    /// Procedure importMagSgnBit.
    #[expect(
        clippy::comparison_chain,
        reason = "the procedure's own if, else if and else"
    )]
    fn import_bit(&mut self, cup: &Cleanup<'_>) -> Result<u32, Error> {
        if self.bits == 0 {
            self.bits = if self.last == 0xFF { 7 } else { 8 };
            if self.pos < cup.pcup {
                self.tmp = cup.mod_dcup(self.pos);
                if self.tmp & (1 << self.bits) != 0 {
                    self.stuffing = true;
                }
            } else if self.pos == cup.pcup {
                self.tmp = 0xFF;
            } else {
                return Err(Error::MagSgn);
            }
            self.last = self.tmp;
            self.pos += 1;
        }
        let bit = self.tmp & 1;
        self.tmp >>= 1;
        self.bits -= 1;
        Ok(bit)
    }
}

/// The MEL bit-stream's state (7.1.3, initMEL) and the MEL decoder's
/// (7.3.3, initMELDecoder).
struct Mel {
    pos: usize,
    bits: u32,
    tmp: u32,
    k: usize,
    run: u32,
    one: bool,
}

/// The MEL code's exponents, MEL_E (T.814 Table 2).
const MEL_E: [u32; 13] = [0, 0, 0, 1, 1, 1, 2, 2, 2, 3, 3, 4, 5];

impl Mel {
    fn new(cup: &Cleanup<'_>) -> Self {
        Self {
            pos: cup.pcup,
            bits: 0,
            tmp: 0,
            k: 0,
            run: 0,
            one: false,
        }
    }

    /// Procedure importMELBit.
    fn import_bit(&mut self, cup: &Cleanup<'_>) -> u32 {
        if self.bits == 0 {
            self.bits = if self.tmp == 0xFF { 7 } else { 8 };
            if self.pos < cup.lcup {
                self.tmp = cup.mod_dcup(self.pos);
                self.pos += 1;
            } else {
                self.tmp = 0xFF;
            }
        }
        self.bits -= 1;
        (self.tmp >> self.bits) & 1
    }

    /// Procedure decodeMELSym.
    fn decode_sym(&mut self, cup: &Cleanup<'_>) -> u32 {
        if self.run == 0 && !self.one {
            let mut eval = MEL_E[self.k];
            if self.import_bit(cup) == 1 {
                self.run = 1 << eval;
                self.k = (self.k + 1).min(12);
            } else {
                self.run = 0;
                while eval > 0 {
                    self.run = 2 * self.run + self.import_bit(cup);
                    eval -= 1;
                }
                self.k = self.k.saturating_sub(1);
                self.one = true;
            }
        }
        if self.run > 0 {
            self.run -= 1;
            0
        } else {
            self.one = false;
            1
        }
    }
}

/// The VLC bit-stream's state (7.1.4).
struct Vlc {
    pos: isize,
    bits: u32,
    tmp: u32,
    last: u32,
}

impl Vlc {
    /// Procedure initVLC.
    fn new(cup: &Cleanup<'_>) -> Self {
        let last = cup.mod_dcup(cup.lcup - 2);
        let tmp = last >> 4;
        Self {
            pos: cup.lcup as isize - 3,
            bits: if tmp & 7 < 7 { 4 } else { 3 },
            tmp,
            last,
        }
    }

    /// Procedure importVLCBit.
    fn import_bit(&mut self, cup: &Cleanup<'_>) -> Result<u32, Error> {
        if self.bits == 0 {
            if self.pos >= cup.pcup as isize {
                self.tmp = cup.mod_dcup(self.pos as usize);
            } else {
                return Err(Error::Vlc);
            }
            self.bits = 8;
            if self.last > 0x8F && self.tmp & 0x7F == 0x7F {
                self.bits = 7;
            }
            self.last = self.tmp;
            self.pos -= 1;
        }
        let bit = self.tmp & 1;
        self.tmp >>= 1;
        self.bits -= 1;
        Ok(bit)
    }
}

/// The SigProp bit-stream's state (7.1.5, initSP).
#[derive(Default)]
struct SigProp {
    pos: usize,
    bits: u32,
    tmp: u32,
    last: u32,
    /// Whether error() was called on a stuffed bit.
    stuffing: bool,
}

impl SigProp {
    /// Procedure importSigPropBit, of the refinement segment `dref`.
    fn import_bit(&mut self, dref: &[u8]) -> u32 {
        if self.bits == 0 {
            self.bits = if self.last == 0xFF { 7 } else { 8 };
            if self.pos < dref.len() {
                self.tmp = u32::from(dref[self.pos]);
                self.pos += 1;
                if self.tmp & (1 << self.bits) != 0 {
                    self.stuffing = true;
                }
            } else {
                self.tmp = 0;
            }
            self.last = self.tmp;
        }
        let bit = self.tmp & 1;
        self.tmp >>= 1;
        self.bits -= 1;
        bit
    }
}

/// The MagRef bit-stream's state (7.1.6).
struct MagRef {
    pos: isize,
    bits: u32,
    tmp: u32,
    last: u32,
}

impl MagRef {
    /// Procedure initMR, of the refinement segment `dref`.
    fn new(dref: &[u8]) -> Self {
        Self {
            pos: dref.len() as isize - 1,
            bits: 0,
            tmp: 0,
            last: 0xFF,
        }
    }

    /// Procedure importMagRefBit.
    fn import_bit(&mut self, dref: &[u8]) -> u32 {
        if self.bits == 0 {
            if self.pos >= 0 {
                self.tmp = u32::from(dref[self.pos as usize]);
                self.pos -= 1;
            } else {
                self.tmp = 0;
            }
            self.bits = 8;
            if self.last > 0x8F && self.tmp & 0x7F == 0x7F {
                self.bits = 7;
            }
            self.last = self.tmp;
        }
        let bit = self.tmp & 1;
        self.tmp >>= 1;
        self.bits -= 1;
        bit
    }
}

/// What a CxtVLC codeword decodes to (7.3.5): the quad's significance
/// pattern rho, its unsigned residual offset u_off and its EMB patterns
/// epsilon^k and epsilon^1, a bit for each of its samples.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Quad {
    pub(super) rho: u32,
    pub(super) u_off: u32,
    pub(super) e_k: u32,
    pub(super) e_1: u32,
}

/// An entry of Annex C: its context, the codeword's bits, the first the
/// lowest, and its length, and what it decodes to.
#[derive(Clone, Copy, Debug)]
pub(super) struct Entry {
    pub(super) context: u32,
    pub(super) cwd: u32,
    pub(super) len: u32,
    pub(super) quad: Quad,
}

/// The entries of an Annex C table, as [`tables`](super::tables) packs
/// them.
pub(super) fn entries(table: &[u32]) -> Vec<Entry> {
    table
        .iter()
        .map(|&e| Entry {
            context: e >> 28,
            cwd: e >> 4 & 0xFF,
            len: e & 15,
            quad: Quad {
                rho: e >> 24 & 15,
                u_off: e >> 20 & 1,
                e_k: e >> 16 & 15,
                e_1: e >> 12 & 15,
            },
        })
        .collect()
}

/// The entries of an Annex C table as the Recommendation prints them
/// ([`annex_c`]).
pub(super) fn annex_entries(table: &[[u8; 7]]) -> Vec<Entry> {
    table
        .iter()
        .map(|&[context, rho, u_off, e_k, e_1, cwd, len]| Entry {
            context: context.into(),
            cwd: cwd.into(),
            len: len.into(),
            quad: Quad {
                rho: rho.into(),
                u_off: u_off.into(),
                e_k: e_k.into(),
                e_1: e_1.into(),
            },
        })
        .collect()
}

/// CxtVLC_table_0 and CxtVLC_table_1, each entry found by its context,
/// length and bits, as test_match and get_match find it.
static TABLES: LazyLock<[Vec<Option<Quad>>; 2]> = LazyLock::new(|| {
    [&CXT_VLC_TABLE_0[..], &CXT_VLC_TABLE_1[..]].map(|table| {
        let mut found = vec![None; 8 * 16 * 256];
        for e in annex_entries(table) {
            found[match_at(e.context, e.cwd, e.len)] = Some(e.quad);
        }
        found
    })
});

/// Where [`TABLES`] holds the entry of context `c` whose codeword is the
/// `len` bits `cwd`.
fn match_at(c: u32, cwd: u32, len: u32) -> usize {
    ((c as usize * 16) + len as usize) * 256 + cwd as usize
}

/// Procedure decodeCxtVLC, for a quad of the first row of quads where
/// `first` says so, of context `c`.
fn decode_cxt_vlc(vlc: &mut Vlc, cup: &Cleanup<'_>, first: bool, c: u32) -> Result<Quad, Error> {
    let table = &TABLES[usize::from(!first)];
    let mut len = 1;
    let mut cwd = vlc.import_bit(cup)?;
    // test_match. Annex C's codes are complete, so that a match is found
    // within seven bits.
    while table[match_at(c, cwd, len)].is_none() {
        assert!(len < 7, "Annex C has a codeword for every 7 bits");
        let bit = vlc.import_bit(cup)?;
        cwd |= bit << len;
        len += 1;
    }
    // get_match.
    Ok(table[match_at(c, cwd, len)].expect("the entry matched"))
}

/// Procedure decodeSigEMB.
fn decode_sig_emb(
    vlc: &mut Vlc,
    mel: &mut Mel,
    cup: &Cleanup<'_>,
    first: bool,
    c: u32,
) -> Result<Quad, Error> {
    if c == 0 && mel.decode_sym(cup) == 0 {
        return Ok(Quad::default());
    }
    decode_cxt_vlc(vlc, cup, first, c)
}

/// Procedure decodeUPrefix.
fn decode_u_prefix(vlc: &mut Vlc, cup: &Cleanup<'_>) -> Result<u32, Error> {
    if vlc.import_bit(cup)? == 1 {
        return Ok(1);
    }
    if vlc.import_bit(cup)? == 1 {
        return Ok(2);
    }
    Ok(if vlc.import_bit(cup)? == 1 { 3 } else { 5 })
}

/// Procedure decodeUSuffix.
fn decode_u_suffix(vlc: &mut Vlc, cup: &Cleanup<'_>, u_pfx: u32) -> Result<u32, Error> {
    if u_pfx < 3 {
        return Ok(0);
    }
    let mut val = vlc.import_bit(cup)?;
    if u_pfx == 3 {
        return Ok(val);
    }
    for i in 1..5 {
        val += vlc.import_bit(cup)? << i;
    }
    Ok(val)
}

/// Procedure decodeUExtension.
fn decode_u_extension(vlc: &mut Vlc, cup: &Cleanup<'_>, u_sfx: u32) -> Result<u32, Error> {
    if u_sfx < 28 {
        return Ok(0);
    }
    let mut val = vlc.import_bit(cup)?;
    for i in 1..4 {
        val += vlc.import_bit(cup)? << i;
    }
    Ok(val)
}

/// Procedure decodeMagSgnValue: `m` bits, and the known-1 bit `i` above
/// them.
fn decode_mag_sgn_value(ms: &mut MagSgn, cup: &Cleanup<'_>, m: u32, i: u32) -> Result<u128, Error> {
    let mut val = 0u128;
    for b in 0..m {
        val += u128::from(ms.import_bit(cup)?) << b;
    }
    Ok(val + (u128::from(i) << m))
}

/// The magnitude exponent of magnitude `mu` (7.3.2, Table 1): the least E
/// for which 2 mu - 1 < 2^E.
fn exponent(mu: u128) -> u32 {
    if mu == 0 {
        0
    } else {
        128 - (2 * mu - 1).leading_zeros()
    }
}

/// Decodes an HT set as T.814 clause 7 has it: its HT cleanup segment
/// `cleanup` and HT refinement segment `refinement`, of which Z_blk
/// (B.3), `z_blk`, says how many passes are decoded, of a code-block `w`
/// by `h` samples whose SigProp neighbourhoods are vertically causal where
/// `vcausal` says so (bit 3 of SPcod).
pub(super) fn decode(
    cleanup: &[u8],
    refinement: &[u8],
    z_blk: u32,
    (w, h): (usize, usize),
    vcausal: bool,
) -> Result<Decoded, Error> {
    let mut out = Decoded {
        magnitude: vec![0; w * h],
        sign: vec![false; w * h],
        refined: vec![false; w * h],
        bit: vec![false; w * h],
        widest_bound: 0,
        magsgn_stuffing: false,
        sigprop_stuffing: false,
    };
    // 7.1.1: no HT segments, and every sample 0.
    if z_blk == 0 {
        return Ok(out);
    }
    let lcup = cleanup.len();
    if !(2..65535).contains(&lcup) {
        return Err(Error::CleanupLength);
    }
    let scup = 16 * usize::from(cleanup[lcup - 1]) + usize::from(cleanup[lcup - 2] & 0x0F);
    if !(2..=lcup.min(4079)).contains(&scup) {
        return Err(Error::SuffixLength);
    }
    let cup = Cleanup {
        d: cleanup,
        lcup,
        pcup: lcup - scup,
    };
    cleanup_pass(&cup, &mut out, w, h)?;
    if z_blk >= 2 {
        sigprop_pass(refinement, &mut out, w, h, vcausal);
    }
    if z_blk == 3 {
        magref_pass(refinement, &mut out, w, h);
    }
    Ok(out)
}

/// The HT cleanup pass (7.3): each quad's significance, EMB patterns and
/// unsigned residual from the MEL and VLC bit-streams, a pair of quads at
/// a time (7.3.4), and then its samples' MagSgn values.
fn cleanup_pass(cup: &Cleanup<'_>, out: &mut Decoded, w: usize, h: usize) -> Result<(), Error> {
    let (qw, qh) = (w.div_ceil(2), h.div_ceil(2));
    // Each quad q's decoded patterns and unsigned residual u_q.
    let mut quads = vec![(Quad::default(), 0u32); qw * qh];
    let mut mel = Mel::new(cup);
    let mut vlc = Vlc::new(cup);
    // sigma_n of sample 4q + j: bit j of the quad's rho.
    let sigma = |quads: &[(Quad, u32)], q: usize, j: u32| quads[q].0.rho >> j & 1;
    for qy in 0..qh {
        let first = qy == 0;
        for pair in (0..qw).step_by(2) {
            let members = if pair + 1 < qw { 2 } else { 1 };
            for x in pair..pair + members {
                let q = qy * qw + x;
                // The neighbours to the left are those of the quad before,
                // and at the start of a row none: Figure 5 has it so, and
                // T.803's codestreams.
                let (f, sf, w_, sw) = if x > 0 {
                    (
                        sigma(&quads, q - 1, 0),
                        sigma(&quads, q - 1, 1),
                        sigma(&quads, q - 1, 2),
                        sigma(&quads, q - 1, 3),
                    )
                } else {
                    (0, 0, 0, 0)
                };
                let c = if first {
                    // Equation 1.
                    (f | sf) + 2 * w_ + 4 * sw
                } else {
                    // Equation 2.
                    let above = q - qw;
                    let n = sigma(&quads, above, 1);
                    let ne = sigma(&quads, above, 3);
                    let nw = if x > 0 {
                        sigma(&quads, above - 1, 3)
                    } else {
                        0
                    };
                    let nf = if x + 1 < qw {
                        sigma(&quads, above + 1, 1)
                    } else {
                        0
                    };
                    (nw | n) + 2 * (w_ | sw) + 4 * (ne | nf)
                };
                quads[q].0 = decode_sig_emb(&mut vlc, &mut mel, cup, first, c)?;
            }
            // 7.3.6: the pair's U-VLC prefixes, then suffixes, then
            // extensions; in the first row, a MEL symbol for a pair of
            // which both have a residual.
            let q1 = qy * qw + pair;
            let off1 = quads[q1].0.u_off == 1;
            let off2 = members == 2 && quads[q1 + 1].0.u_off == 1;
            let both = first && off1 && off2;
            let mel12 = if both { mel.decode_sym(cup) } else { 0 };
            let pfx1 = if off1 {
                decode_u_prefix(&mut vlc, cup)?
            } else {
                0
            };
            let pfx2 = if !off2 {
                0
            } else if both && mel12 == 0 && pfx1 > 2 {
                // u_1 > 2: the second's prefix is one bit.
                vlc.import_bit(cup)? + 1
            } else {
                decode_u_prefix(&mut vlc, cup)?
            };
            let sfx1 = if off1 {
                decode_u_suffix(&mut vlc, cup, pfx1)?
            } else {
                0
            };
            let sfx2 = if off2 {
                decode_u_suffix(&mut vlc, cup, pfx2)?
            } else {
                0
            };
            let ext1 = if off1 {
                decode_u_extension(&mut vlc, cup, sfx1)?
            } else {
                0
            };
            let ext2 = if off2 {
                decode_u_extension(&mut vlc, cup, sfx2)?
            } else {
                0
            };
            // Formula 3, and Formula 4 where both have one and the MEL
            // symbol is 1.
            let base = if both && mel12 == 1 { 2 } else { 0 };
            if off1 {
                quads[q1].1 = base + pfx1 + sfx1 + 4 * ext1;
            }
            if off2 {
                quads[q1 + 1].1 = base + pfx2 + sfx2 + 4 * ext2;
            }
        }
    }

    // 7.3.7 and 7.3.8: each quad's exponent bound from its predictor and
    // residual, and its samples' MagSgn values, in the quads' order.
    let mut ms = MagSgn::default();
    let mut exponents = vec![0u32; w * h];
    // The exponent of a sample, 0 for a padded one.
    let at = |exponents: &[u32], x: usize, y: usize| {
        if x < w && y < h {
            exponents[y * w + x]
        } else {
            0
        }
    };
    for qy in 0..qh {
        for qx in 0..qw {
            let (quad, u) = quads[qy * qw + qx];
            let kappa = if qy == 0 {
                1
            } else {
                // Equation 5, from the bottom row of the quads above.
                let gamma = u32::from(!matches!(quad.rho, 0 | 1 | 2 | 4 | 8));
                let y = 2 * qy - 1;
                let n = at(&exponents, 2 * qx, y);
                let ne = at(&exponents, 2 * qx + 1, y);
                let nw = if qx > 0 {
                    at(&exponents, 2 * qx - 1, y)
                } else {
                    0
                };
                let nf = if qx + 1 < qw {
                    at(&exponents, 2 * qx + 2, y)
                } else {
                    0
                };
                1.max(gamma * nw.max(n).max(ne).max(nf).saturating_sub(1))
            };
            let bound = kappa + u;
            if quad.rho != 0 {
                out.widest_bound = out.widest_bound.max(bound);
            }
            for j in 0..4 {
                let sigma = quad.rho >> j & 1;
                // m_n = sigma_n U_q - k_n, which is 0 for an insignificant
                // sample: its k_n and i_n are 0.
                let m = sigma * bound - (quad.e_k >> j & 1);
                if m >= 127 {
                    return Err(Error::Wide);
                }
                let v = decode_mag_sgn_value(&mut ms, cup, m, quad.e_1 >> j & 1)?;
                if sigma == 0 {
                    continue;
                }
                let (x, y) = (2 * qx + (j >> 1) as usize, 2 * qy + (j & 1) as usize);
                if x >= w || y >= h {
                    return Err(Error::Padded);
                }
                let n = y * w + x;
                out.magnitude[n] = v / 2 + 1;
                out.sign[n] = v % 2 == 1;
                exponents[n] = exponent(out.magnitude[n]);
            }
        }
    }
    out.magsgn_stuffing = ms.stuffing;
    Ok(())
}

/// The samples of a block `w` by `h` in the stripe-oriented scan of 7.4
/// and 7.5, stripes of four rows, each column by column: `(x, y)` of each,
/// grouped by stripe and by groups of four columns.
fn stripes(w: usize, h: usize) -> impl Iterator<Item = Vec<(usize, usize)>> {
    (0..h).step_by(4).flat_map(move |y0| {
        (0..w).step_by(4).map(move |x0| {
            let mut group = Vec::new();
            for x in x0..(x0 + 4).min(w) {
                for y in y0..(y0 + 4).min(h) {
                    group.push((x, y));
                }
            }
            group
        })
    })
}

/// The HT SigProp pass (7.4): decodeSigPropMag over each group of four
/// columns of a stripe, then decodeSigPropSign over the same samples.
fn sigprop_pass(dref: &[u8], out: &mut Decoded, w: usize, h: usize, vcausal: bool) {
    let mut sp = SigProp::default();
    // The cleanup pass's significance.
    let sigma: Vec<bool> = out.magnitude.iter().map(|&mu| mu != 0).collect();
    // Where a sample lies in the stripe-oriented scan.
    let order = |x: usize, y: usize| (y / 4, x, y % 4);
    for group in stripes(w, h) {
        for &(x, y) in &group {
            // decodeSigPropMag.
            let n = y * w + x;
            let mut mbr = false;
            if !sigma[n] {
                for (dx, dy) in [
                    (-1, -1),
                    (0, -1),
                    (1, -1),
                    (-1, 0),
                    (1, 0),
                    (-1, 1),
                    (0, 1),
                    (1, 1),
                ] {
                    let (Some(nx), Some(ny)) = (x.checked_add_signed(dx), y.checked_add_signed(dy))
                    else {
                        continue;
                    };
                    // The propagation neighbourhood: neighbours within the
                    // block, and under vertically causal contexts within
                    // the same stripe or one before.
                    if nx >= w || ny >= h || (vcausal && ny / 4 > y / 4) {
                        continue;
                    }
                    let j = ny * w + nx;
                    mbr |= sigma[j];
                    // The scan-causal neighbourhood.
                    if order(nx, ny) < order(x, y) {
                        mbr |= out.bit[j];
                    }
                }
            }
            if mbr {
                out.refined[n] = true;
                out.bit[n] = sp.import_bit(dref) == 1;
            }
        }
        for &(x, y) in &group {
            // decodeSigPropSign.
            let n = y * w + x;
            if out.bit[n] {
                out.sign[n] = sp.import_bit(dref) == 1;
            }
        }
    }
    out.sigprop_stuffing = sp.stuffing;
}

/// The HT MagRef pass (7.5): decodeMagRefValue for each sample.
fn magref_pass(dref: &[u8], out: &mut Decoded, w: usize, h: usize) {
    let mut mr = MagRef::new(dref);
    for group in stripes(w, h) {
        for (x, y) in group {
            let n = y * w + x;
            if out.magnitude[n] != 0 {
                out.refined[n] = true;
                out.bit[n] = mr.import_bit(dref) == 1;
            }
        }
    }
}

#[cfg(test)]
mod tests;
