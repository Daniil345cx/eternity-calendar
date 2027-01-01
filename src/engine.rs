// SPDX-License-Identifier: AGPL-3.0-only

use crate::collatz::{
    self, CYCLE_DETECTION_AFTER, SIEVE_SIZE, SieveCursor, collatz_converges_interruptible,
};
use crate::engine_common::{ArithmeticError, BigUint, CALENDAR_DIGITS};

pub(super) struct CollatzEngine {
    sieve: SieveCursor,
    checkpoint: BigUint,
    hare: BigUint,
}

impl CollatzEngine {
    fn new(current: &BigUint) -> Self {
        Self {
            sieve: SieveCursor::new(current.limbs[0] as usize & (SIEVE_SIZE - 1)),
            checkpoint: BigUint::from_u128(1),
            hare: BigUint::from_u128(1),
        }
    }
}

// Store the active engine inline rather than allocate it separately.
#[allow(clippy::large_enum_variant)]
pub(super) enum Engine {
    Collatz(CollatzEngine),
    ErdosStrauss(erdos_strauss::ErdosStraussEngine),
}

impl Engine {
    pub(super) fn collatz(current: &BigUint) -> Self {
        Self::Collatz(CollatzEngine::new(current))
    }

    pub(super) fn erdos_strauss(current: &BigUint) -> Self {
        Self::ErdosStrauss(erdos_strauss::ErdosStraussEngine::new(current))
    }

    pub(super) fn process_batch(
        &mut self,
        cal: &mut [u128; CALENDAR_DIGITS],
        iter: &mut u128,
        current: &mut BigUint,
        checkpoint: &mut impl FnMut(&BigUint) -> bool,
    ) -> Result<Option<(u128, bool)>, ArithmeticError> {
        match self {
            Self::Collatz(engine) => {
                collatz::process_batch(cal, iter, current, &mut engine.sieve, |number, precalc| {
                    collatz_converges_interruptible(
                        number,
                        precalc,
                        &mut engine.checkpoint,
                        &mut engine.hare,
                        CYCLE_DETECTION_AFTER,
                        || checkpoint(number),
                    )
                })
            }
            Self::ErdosStrauss(engine) => engine.process_batch(cal, iter, current),
        }
    }
}

use crate::erdos_strauss;
