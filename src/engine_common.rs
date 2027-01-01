// SPDX-License-Identifier: AGPL-3.0-only

pub(super) const CALENDAR_DIGITS: usize = 7;
pub(super) const MAX_NUMBER_LIMBS: usize = 32;

#[derive(Clone, Copy, Debug)]
pub(super) struct BigUintN<const LIMBS: usize> {
    pub(super) limbs: [u64; LIMBS],
    pub(super) len: usize,
}

impl<const LIMBS: usize> PartialEq for BigUintN<LIMBS> {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl<const LIMBS: usize> Eq for BigUintN<LIMBS> {}

impl<const LIMBS: usize> PartialOrd for BigUintN<LIMBS> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl<const LIMBS: usize> Ord for BigUintN<LIMBS> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.len.cmp(&other.len).then_with(|| {
            self.as_slice()
                .iter()
                .rev()
                .cmp(other.as_slice().iter().rev())
        })
    }
}

pub(super) type BigUint = BigUintN<MAX_NUMBER_LIMBS>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ArithmeticError {
    Overflow,
    SearchLimit,
    Interrupted,
}
