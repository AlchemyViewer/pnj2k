//! Which HT set a decoder takes of a code-block's contributions. The
//! passes themselves are tested with the coder that makes them, in
//! `encoder/ht/tests.rs`.

use super::*;
use crate::tile::NONE;

/// Contributions of `(bytes, passes, begins a segment)` each.
fn contributions(given: &[(u32, u16, bool)]) -> Vec<Contribution> {
    let mut start = 0;
    given
        .iter()
        .map(|&(len, passes, new_segment)| {
            start += len as usize;
            Contribution {
                start: start - len as usize,
                len,
                passes,
                layer: 0,
                new_segment,
                next: NONE,
            }
        })
        .collect()
}

fn set(index: u32, cleanup: Range<usize>, refinement: Range<usize>, passes: u32) -> Set {
    Set {
        index,
        cleanup,
        refinement,
        refinement_passes: passes,
        outside: false,
    }
}

/// The same, where contributions outside it hold bytes.
fn with_outside(set: Set) -> Set {
    Set {
        outside: true,
        ..set
    }
}

#[test]
fn the_first_bytes_end_with_the_first_cleanup_pass() {
    let found = |given: &[(u32, u16, bool)]| find_set(&contributions(given), u32::MAX);
    // One cleanup pass, and one with its two refinement passes.
    assert_eq!(found(&[(9, 1, true)]), Ok(Some(set(0, 0..1, 1..1, 0))));
    assert_eq!(
        found(&[(9, 1, true), (4, 2, true)]),
        Ok(Some(set(0, 0..1, 1..2, 2)))
    );
    // Placeholder passes, three to a bit-plane skipped, in the cleanup
    // pass's segment or in segments before it.
    assert_eq!(found(&[(9, 7, true)]), Ok(Some(set(2, 0..1, 1..1, 0))));
    assert_eq!(
        found(&[(0, 2, true), (9, 2, false), (4, 1, true), (3, 1, false)]),
        Ok(Some(set(1, 0..2, 2..4, 2)))
    );
    assert_eq!(
        found(&[(0, 3, true), (9, 1, true), (4, 1, true)]),
        Ok(Some(set(1, 1..2, 2..3, 1)))
    );
    // Nothing but placeholders, and nothing at all.
    assert_eq!(found(&[(0, 3, true), (0, 2, true)]), Ok(None));
    assert_eq!(found(&[]), Ok(None));
    // Bytes that end where no cleanup pass lies.
    assert_eq!(found(&[(9, 2, true)]), Err(()));
    assert_eq!(found(&[(0, 1, true), (9, 2, true)]), Err(()));
}

#[test]
fn the_last_set_with_a_cleanup_pass_is_taken() {
    let found = |given: &[(u32, u16, bool)]| find_set(&contributions(given), u32::MAX);
    // A second set takes the first's place, with its own refinement: the
    // first's bytes lie outside it.
    assert_eq!(
        found(&[
            (9, 1, true),
            (4, 2, true),
            (20, 1, true),
            (6, 1, true),
            (5, 1, false)
        ]),
        Ok(Some(with_outside(set(1, 2..3, 3..5, 2))))
    );
    // A set of no bytes skips a bit-plane and is not taken, and neither
    // are refinement passes that follow it, which hold no bytes; where they
    // hold some (T.814 B.3 has them hold none), those lie outside the set.
    assert_eq!(
        found(&[(9, 1, true), (4, 2, true), (0, 1, true), (0, 2, true)]),
        Ok(Some(set(0, 0..1, 1..2, 2)))
    );
    assert_eq!(
        found(&[(9, 1, true), (4, 2, true), (0, 1, true), (3, 2, true)]),
        Ok(Some(with_outside(set(0, 0..1, 1..2, 2))))
    );
    assert_eq!(
        found(&[
            (9, 1, true),
            (0, 2, true),
            (0, 1, true),
            (0, 2, true),
            (30, 1, true)
        ]),
        Ok(Some(with_outside(set(2, 4..5, 5..5, 0))))
    );
}

/// Where a set does not decode, the last before it is taken, with the
/// refinement passes of its own: the sets before set `below`.
#[test]
fn the_set_before_one_is_found() {
    let given = contributions(&[
        (0, 3, true),
        (9, 1, true),
        (4, 2, true),
        (0, 1, true),
        (0, 2, true),
        (20, 1, true),
        (6, 1, true),
    ]);
    assert_eq!(
        find_set(&given, u32::MAX),
        Ok(Some(with_outside(set(3, 5..6, 6..7, 1))))
    );
    assert_eq!(find_set(&given, 3), Ok(Some(set(1, 1..2, 2..3, 2))));
    assert_eq!(find_set(&given, 2), Ok(Some(set(1, 1..2, 2..3, 2))));
    assert_eq!(find_set(&given, 1), Ok(None));
    assert_eq!(find_set(&given, 0), Ok(None));
}
