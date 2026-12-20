//! Code-blocks decoded on the thread that synthesises into a strip that
//! holds Tier-1's samples as they come ([`HELD_I16`](super::HELD_I16)),
//! where the HT decoder writes an HT block's samples into the strip
//! itself: twins of [`Ctx::decode_block`] and of [`decode_gathered`] that
//! hand Tier-1 the strip, apart from them, so that every other block's
//! decode is the code it was.

use super::{
    Band, CodeBlock, Contribution, Ctx, Error, Faults, Input, Kind, Mode, Needs, block_planes,
    decode_as_part1, decode_gathered, ends_with_ff, rules, strict, taken,
};
use crate::codestream::block_style;
use crate::tier1::{self, Block};

impl Ctx<'_> {
    /// [`decode_block`](Ctx::decode_block) of a block whose samples go to
    /// `held` as a strip holds them, as Tier-1 gives them
    /// ([`HELD_I16`](super::HELD_I16)), `(samples, stride)`: the strip's
    /// from the block's first, rows `stride` apart. Gives too whether
    /// Tier-1 wrote them there itself, as the HT decoder does of most HT
    /// code-blocks ([`tier1::Decoder::decode_ht_held`]), where they then
    /// need no [`store_block`](super::store_block); where it did not,
    /// `held` may hold some of them.
    pub(crate) fn decode_block_held(
        &mut self,
        band: &Band,
        cb: &CodeBlock,
        (roi, style): (u32, u8),
        held: (&mut [i16], usize),
    ) -> Result<(bool, bool), Error> {
        self.cancelled()?;
        let Some(planes) = block_planes(band, cb, roi) else {
            return Ok((false, false));
        };
        if cb.passes == 0 {
            return Ok((false, false));
        }
        let input = Input {
            data: self.data,
            tile: self.tile,
            layers: self.layers,
            strict: self.w.mode() == Mode::Strict,
        };
        // As `decode_passes` gathers and reserves.
        self.gather.clear();
        let mut needs = Needs::default();
        for c in taken(&input, cb) {
            self.gather.try_reserve(1)?;
            self.gather.push(*c);
            needs.add(c);
        }
        if needs.passes == 0 {
            return Ok((false, false));
        }
        let mut room = tier1::Room::default();
        needs.room(&mut room, cb, planes, style, input.strict);
        self.t1.reserve(&room)?;
        let at = (band, cb);
        let (faults, wrote) =
            decode_gathered_held(self.t1, self.gather, &input, at, planes, style, held);
        self.report(faults)?;
        Ok((true, wrote))
    }
}

/// [`decode_gathered`], of an HT code-block's samples where it can into
/// `held` ([`Ctx::decode_block_held`]), giving whether it did. A block of
/// another style goes to `decode_gathered`, so that Tier-1's `decode`
/// keeps its one caller, which takes it in line.
fn decode_gathered_held(
    t1: &mut tier1::Decoder,
    gather: &mut [Contribution],
    input: &Input<'_>,
    (band, cb): (&Band, &CodeBlock),
    planes: u32,
    style: u8,
    held: (&mut [i16], usize),
) -> (Faults, bool) {
    let own = cb.style(style);
    if own & block_style::HT == 0 {
        let faults = decode_gathered(t1, gather, input, band, cb, planes, style);
        return (faults, false);
    }
    let _tier1 = crate::timing::scope(crate::timing::Stage::Tier1);
    // One that may be of either kind is decoded as `decode_gathered`
    // decodes it; the rules it is held to keep its samples out of `held`.
    let either = cb.kind == Kind::Either;
    let blk = Block {
        width: cb.rect.width(),
        height: cb.rect.height(),
        orient: band.orient,
        style: own,
        planes,
        // The zero bit-planes and those coded: Mb and the shift.
        top: planes + u32::from(cb.zero_planes),
        contributions: gather,
        strict: if either {
            Some(rules(input, band))
        } else {
            strict(input, band)
        },
    };
    let (mut faults, mut wrote) = t1.decode_ht_held(input.data, &blk, Some(held));
    #[cfg(test)]
    super::BLOCKS_DECODED.with(|n| n.set(n.get() + 1));
    if either && (faults.damaged || faults.irregular) {
        faults = decode_as_part1(t1, gather, input, band, cb, planes, style);
        wrote = false;
    }
    if input.strict {
        faults.termination |= ends_with_ff(input.data, gather);
    }
    (faults, wrote)
}
