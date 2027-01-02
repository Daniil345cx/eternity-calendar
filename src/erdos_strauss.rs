// SPDX-License-Identifier: AGPL-3.0-only

use crate::engine_common::{ArithmeticError, BigUint, BigUintN, CALENDAR_DIGITS, MAX_NUMBER_LIMBS};
use std::sync::OnceLock;

#[path = "erdos_strauss_sieve.rs"]
mod sieve_table;
use sieve_table::DeltaTable as EsSieveTable;

const MODULUS: u64 = 29_682_952_539_240;
const SEG_LEN: u64 = 38_798_760;
const BASE_RESIDUES: [usize; 6] = [1, 121, 169, 289, 361, 529];
const SMALL_PRIMES: [u64; 11] = [3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37];
const SEGMENT_PRIMES: &[u64] = &[11, 13, 17, 19, 23, 29, 31, 37];
#[cfg(test)]
const STREAM_PRIME_PRODUCTS: [u64; 3] = [162_490_421, 98_733_594_781, 1_247_644_544_258_044_721];
const WINDOW_LEN: usize = 262_144;
const SIEVE_PRIME_LIMIT: usize = 4_096;
const FILTER_PRIMES: usize = 64;
const CANDIDATE_BATCH: usize = 256;
const PRIMES_UNDER_256: [u64; 54] = [
    2, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37, 41, 43, 47, 53, 59, 61, 67, 71, 73, 79, 83, 89, 97,
    101, 103, 107, 109, 113, 127, 131, 137, 139, 149, 151, 157, 163, 167, 173, 179, 181, 191, 193,
    197, 199, 211, 223, 227, 229, 233, 239, 241, 251,
];
const FAST_DECOMPOSITION_M_LIMIT: u64 = 127;
const DIVISOR_STACK_CAPACITY: usize = 512;
const ES_LIMBS: usize = 16;
static MORDELL_PAIRS: OnceLock<Vec<(u64, u64)>> = OnceLock::new();
type SalleCertificate = (u64, u64, u64, u64, u32);
static SALLE_CERTIFICATES: OnceLock<Vec<SalleCertificate>> = OnceLock::new();
static PRIMES_UNDER_2001: OnceLock<Vec<(u64, u64, u64)>> = OnceLock::new();
static SIEVE_PRIMES: OnceLock<Vec<u64>> = OnceLock::new();
static FILTER_DIVISORS: OnceLock<Vec<(u64, u64, u64)>> = OnceLock::new();
static SEGMENT_RULES: OnceLock<Vec<SegmentRule>> = OnceLock::new();

struct SegmentRule {
    modulus: u64,
    target: u64,
    gcd: u64,
    stride: u64,
    inverse: u64,
}

pub(super) type EsBigUint = BigUintN<ES_LIMBS>;

impl EsBigUint {
    fn from_u64(value: u64) -> Self {
        Self::from_limbs(&[value])
    }
    fn try_div_small(&mut self, divisor: u64) -> bool {
        debug_assert_ne!(divisor, 0);
        let mut quotient = *self;
        let mut remainder = 0u128;
        for limb in quotient.limbs[..quotient.len].iter_mut().rev() {
            let value = (remainder << 64) | *limb as u128;
            *limb = (value / divisor as u128) as u64;
            remainder = value % divisor as u128;
        }
        if remainder != 0 {
            return false;
        }
        while quotient.len > 1 && quotient.limbs[quotient.len - 1] == 0 {
            quotient.len -= 1;
        }
        *self = quotient;
        true
    }
    fn from_shared(value: &BigUint) -> Result<Self, ArithmeticError> {
        if value.len() > ES_LIMBS {
            return Err(ArithmeticError::Overflow);
        }
        Ok(Self::from_limbs(value.as_slice()))
    }
    fn copy_to_shared(&self, out: &mut BigUint) {
        out.limbs = [0; MAX_NUMBER_LIMBS];
        out.limbs[..self.len].copy_from_slice(self.as_slice());
        out.len = self.len;
    }
    fn add_mod(&self, rhs: &Self, modulus: &Self) -> Result<Self, ArithmeticError> {
        let mut threshold = *modulus;
        threshold.sub_assign(rhs);
        if *self >= threshold {
            let mut out = *self;
            out.sub_assign(&threshold);
            return Ok(out);
        }
        let mut out = *self;
        let mut carry = 0u128;
        for (i, limb) in out.limbs.iter_mut().enumerate() {
            let lhs = self.as_slice().get(i).copied().unwrap_or(0);
            let rhs = rhs.as_slice().get(i).copied().unwrap_or(0);
            let sum = lhs as u128 + rhs as u128 + carry;
            *limb = sum as u64;
            carry = sum >> 64;
        }
        if carry != 0 {
            return Err(ArithmeticError::Overflow);
        }
        out.len = ES_LIMBS;
        while out.len > 1 && out.limbs[out.len - 1] == 0 {
            out.len -= 1;
        }
        if out >= *modulus {
            out.sub_assign(modulus);
        }
        Ok(out)
    }
    #[cfg(test)]
    fn mul_mod(lhs: &Self, rhs: &Self, modulus: &Self) -> Result<Self, ArithmeticError> {
        let mut a = *lhs;
        while a >= *modulus {
            a.sub_assign(modulus);
        }
        let mut out = Self::from_u64(0);
        for &word in rhs.as_slice() {
            let mut bits = word;
            for _ in 0..64 {
                if bits & 1 != 0 {
                    out = out.add_mod(&a, modulus)?;
                }
                bits >>= 1;
                a = a.add_mod(&a, modulus)?;
            }
        }
        Ok(out)
    }
    #[cfg(test)]
    fn mod_pow(base: &Self, exp: &Self, modulus: &Self) -> Result<Self, ArithmeticError> {
        let mut result = Self::from_u64(1);
        let mut power = *base;
        for &word in exp.as_slice() {
            let mut bits = word;
            for _ in 0..64 {
                if bits & 1 != 0 {
                    result = Self::mul_mod(&result, &power, modulus)?;
                }
                bits >>= 1;
                power = Self::mul_mod(&power, &power, modulus)?;
            }
        }
        Ok(result)
    }
}

struct MontgomeryCtx {
    modulus: EsBigUint,
    n0_inv: u64,
    one: EsBigUint,
    r2: EsBigUint,
}

impl MontgomeryCtx {
    fn new(modulus: &EsBigUint) -> Self {
        assert!(modulus.limbs[0] & 1 == 1 && *modulus > EsBigUint::from_u64(1));
        let mut inverse = 1u64;
        for _ in 0..6 {
            inverse =
                inverse.wrapping_mul(2u64.wrapping_sub(modulus.limbs[0].wrapping_mul(inverse)));
        }
        let top_bits = 64 - modulus.limbs[modulus.len - 1].leading_zeros() as usize;
        let mut high = EsBigUint::from_u64(0);
        high.len = modulus.len;
        high.limbs[modulus.len - 1] = 1u64 << (top_bits - 1);
        let mut difference = *modulus;
        difference.sub_assign(&high);
        let mut r = high;
        r.sub_assign(&difference);
        for _ in top_bits..64 {
            r = r.add_mod(&r, modulus).expect("reduced modular sum");
        }
        let mut ctx = Self {
            modulus: *modulus,
            n0_inv: inverse.wrapping_neg(),
            one: r,
            r2: r,
        };
        // (2R)^(64k) in Montgomery form is R^2 modulo the modulus.
        let two = r.add_mod(&r, modulus).expect("reduced modular sum");
        let exponent = 64 * modulus.len;
        let mut power = two;
        for bit in (0..exponent.ilog2()).rev() {
            power = ctx.montgomery_mul(&power, &power);
            if exponent & (1usize << bit) != 0 {
                power = ctx.montgomery_mul(&power, &two);
            }
        }
        ctx.r2 = power;
        ctx
    }

    // Both operands must be reduced; the extra limbs retain the CIOS carry.
    fn montgomery_mul(&self, a: &EsBigUint, b: &EsBigUint) -> EsBigUint {
        debug_assert!(*a < self.modulus && *b < self.modulus);
        let k = self.modulus.len;
        let mut t = [0u64; ES_LIMBS + 2];
        for i in 0..k {
            let ai = a.as_slice().get(i).copied().unwrap_or(0);
            let mut carry = 0u128;
            for (j, slot) in t[..k].iter_mut().enumerate() {
                let bj = b.as_slice().get(j).copied().unwrap_or(0);
                let sum = *slot as u128 + ai as u128 * bj as u128 + carry;
                *slot = sum as u64;
                carry = sum >> 64;
            }
            let sum = t[k] as u128 + carry;
            t[k] = sum as u64;
            t[k + 1] = (sum >> 64) as u64;

            let m = t[0].wrapping_mul(self.n0_inv);
            carry = 0;
            for (j, slot) in t[..k].iter_mut().enumerate() {
                let sum = *slot as u128 + m as u128 * self.modulus.limbs[j] as u128 + carry;
                *slot = sum as u64;
                carry = sum >> 64;
            }
            let sum = t[k] as u128 + carry;
            t[k] = sum as u64;
            t[k + 1] += (sum >> 64) as u64;
            debug_assert_eq!(t[0], 0);
            t.copy_within(1..k + 2, 0);
            t[k + 1] = 0;
        }
        let mut result = EsBigUint::from_limbs(&t[..k]);
        while result.len > 1 && result.limbs[result.len - 1] == 0 {
            result.len -= 1;
        }
        if t[k] != 0 {
            // Subtract from the k+1 limb value, retaining the low k limbs.
            let mut borrow = 0u128;
            for (limb, &n) in result.limbs[..k].iter_mut().zip(self.modulus.as_slice()) {
                let rhs = n as u128 + borrow;
                let lhs = *limb as u128;
                *limb = lhs.wrapping_sub(rhs) as u64;
                borrow = u128::from(lhs < rhs);
            }
            debug_assert_eq!(t[k] as u128, borrow);
            result.len = k;
            while result.len > 1 && result.limbs[result.len - 1] == 0 {
                result.len -= 1;
            }
        } else if result >= self.modulus {
            result.sub_assign(&self.modulus);
        }
        result
    }

    fn to_montgomery(&self, value: &EsBigUint) -> EsBigUint {
        self.montgomery_mul(value, &self.r2)
    }

    // Returns a Montgomery-domain result; base must be reduced.
    fn mod_pow_montgomery(&self, base: &EsBigUint, exp: &EsBigUint) -> EsBigUint {
        let mut powers = [self.one; 16];
        powers[1] = self.to_montgomery(base);
        for i in 2..16 {
            powers[i] = self.montgomery_mul(&powers[i - 1], &powers[1]);
        }
        let mut result = self.one;
        let mut started = false;
        for &limb in exp.as_slice().iter().rev() {
            for shift in (0..64).step_by(4).rev() {
                let digit = ((limb >> shift) & 15) as usize;
                if !started && digit == 0 {
                    continue;
                }
                if started {
                    for _ in 0..4 {
                        result = self.montgomery_mul(&result, &result);
                    }
                }
                result = self.montgomery_mul(&result, &powers[digit]);
                started = true;
            }
        }
        result
    }
}

pub(super) struct ErdosStraussEngine {
    table: &'static EsSieveTable,
    divisor_residues: Vec<(u64, u64)>,
    next_divisor_residues: Vec<(u64, u64)>,
    p_powers: Vec<u64>,
    factors: Vec<(u64, u32)>,
    divisors: Vec<u128>,
    index: usize,
    next_residue: u64,
    number: EsBigUint,
    residue: u64,
    base_remainders: Vec<u64>,
}

impl ErdosStraussEngine {
    pub(super) fn new(current: &BigUint) -> Self {
        SIEVE_PRIMES.get_or_init(sieve_primes);
        let number =
            EsBigUint::from_shared(current).expect("Erdos-Strauss state exceeds 1024 bits");
        let table = sieve_table::table(
            std::path::Path::new("."),
            generate_segment_into,
            first_segment_candidate,
        )
        .expect("failed to load or build Erdos-Strauss sieve");
        Self::with_table(number, table)
    }

    fn with_table(number: EsBigUint, table: &'static EsSieveTable) -> Self {
        let residue = number.rem_u64(MODULUS);
        let (index, next_residue) = table.locate(residue);
        Self {
            table,
            divisor_residues: Vec::with_capacity(DIVISOR_STACK_CAPACITY),
            next_divisor_residues: Vec::with_capacity(DIVISOR_STACK_CAPACITY),
            p_powers: Vec::with_capacity(65),
            factors: Vec::with_capacity(64),
            divisors: Vec::new(),
            index,
            next_residue,
            number,
            residue,
            base_remainders: SIEVE_PRIMES
                .get_or_init(sieve_primes)
                .iter()
                .take(FILTER_PRIMES)
                .map(|&prime| number.rem_u64(prime))
                .collect(),
        }
    }

    pub(super) fn process_batch(
        &mut self,
        cal: &mut [u128; CALENDAR_DIGITS],
        iter: &mut u128,
        current: &mut BigUint,
    ) -> Result<Option<(u128, bool)>, ArithmeticError> {
        let saved = (self.index, self.next_residue, self.number, self.residue);
        let saved_cal = *cal;
        let saved_iter = *iter;
        let saved_remainders = self.base_remainders.clone();
        let result = self.process_batch_inner(cal, iter, current);
        if result.is_err() {
            (self.index, self.next_residue, self.number, self.residue) = saved;
            *cal = saved_cal;
            *iter = saved_iter;
            self.base_remainders = saved_remainders;
        }
        result
    }

    fn process_batch_inner(
        &mut self,
        cal: &mut [u128; CALENDAR_DIGITS],
        iter: &mut u128,
        current: &mut BigUint,
    ) -> Result<Option<(u128, bool)>, ArithmeticError> {
        let mut processed = 0u128;
        let mut steps = 0usize;
        while steps < 65_536 {
            let room = u128::MAX - *iter;
            let mut limit = (WINDOW_LEN as u128).min(room) as u64;
            if room == WINDOW_LEN as u128 {
                limit -= 1;
            }
            let window_base = self.number;
            let mut index = self.index;
            let mut offset = if self.next_residue >= self.residue {
                self.next_residue - self.residue
            } else {
                MODULUS - self.residue + self.next_residue
            };
            let mut used = 0;
            let max_steps = CANDIDATE_BATCH.min(65_536 - steps);
            while offset < limit || (room == limit as u128 && offset == limit && used == 0) {
                if candidate_passes_filter(&window_base, offset, &self.base_remainders) {
                    let mut candidate = window_base;
                    candidate.add_small(offset as u128)?;
                    let prime = if candidate.len == 1 {
                        is_prime_u64(candidate.limbs[0])
                    } else {
                        is_probable_prime(&candidate)?
                    };
                    if prime {
                        match decompose_big(
                            &candidate,
                            &mut self.divisor_residues,
                            &mut self.next_divisor_residues,
                            &mut self.p_powers,
                            &mut self.factors,
                            &mut self.divisors,
                        ) {
                            Ok(false) => {
                                self.number = candidate;
                                self.residue = add_residue(self.residue, offset);
                                (self.index, self.next_residue) = self.table.locate(self.residue);
                                self.update_filter_remainders(offset);
                                *iter += offset as u128;
                                self.number.copy_to_shared(current);
                                return Ok(None);
                            }
                            Ok(true) => {}
                            Err(error) => return Err(error),
                        }
                    }
                }
                offset += self.table.delta(index) as u64;
                index += 1;
                if index == self.table.len() {
                    index = 0;
                }
                used += 1;
                if used == max_steps {
                    break;
                }
            }
            let span = if used == max_steps && (offset as u128) < room {
                offset
            } else {
                limit
            };
            let reduced_offset = if offset >= MODULUS {
                offset - MODULUS
            } else {
                offset
            };
            let next_residue = add_residue(self.residue, reduced_offset);
            self.number.add_small(span as u128)?;
            self.residue = add_residue(self.residue, span);
            self.index = index;
            self.next_residue = next_residue;
            self.update_filter_remainders(span);
            *iter += span as u128;
            processed += span as u128;
            steps += used;
            if *iter == u128::MAX {
                advance_calendar_if_needed(cal, iter);
                self.number.copy_to_shared(current);
                return Ok(Some((processed, true)));
            }
        }
        self.number.copy_to_shared(current);
        Ok(Some((processed, false)))
    }

    fn update_filter_remainders(&mut self, span: u64) {
        let primes = SIEVE_PRIMES.get_or_init(sieve_primes);
        for (remainder, &prime) in self.base_remainders.iter_mut().zip(primes.iter()) {
            let add = span % prime;
            let sum = *remainder + add;
            *remainder = if sum >= prime { sum - prime } else { sum };
        }
    }

    #[cfg(test)]
    fn process_batch_general(
        &mut self,
        cal: &mut [u128; CALENDAR_DIGITS],
        iter: &mut u128,
        current: &mut BigUint,
    ) -> Result<Option<(u128, bool)>, ArithmeticError> {
        let mut processed = 0u128;
        let mut tick = false;
        for _ in 0..65_536 {
            let distance = if self.next_residue >= self.residue {
                self.next_residue - self.residue
            } else {
                MODULUS - self.residue + self.next_residue
            };
            let room = u128::MAX - *iter;
            if distance as u128 > room {
                let advance = room as u64;
                self.number.add_small(advance as u128)?;
                self.residue += advance;
                if self.residue >= MODULUS {
                    self.residue -= MODULUS;
                }
                processed += room;
                *iter = u128::MAX;
                advance_calendar_if_needed(cal, iter);
                tick = true;
                break;
            }
            if distance != 0 {
                self.number.add_small(distance as u128)?;
                self.residue += distance;
                if self.residue >= MODULUS {
                    self.residue -= MODULUS;
                }
                *iter += distance as u128;
                processed += distance as u128;
            }
            let prime = if self.number.len == 1 {
                let n = self.number.limbs[0];
                !has_batch_factor(&self.number) && is_prime_u64(n)
            } else {
                !has_batch_factor(&self.number) && is_probable_prime(&self.number)?
            };
            if prime {
                match decompose_big(
                    &self.number,
                    &mut self.divisor_residues,
                    &mut self.next_divisor_residues,
                    &mut self.p_powers,
                    &mut self.factors,
                    &mut self.divisors,
                ) {
                    Ok(false) => {
                        self.number.copy_to_shared(current);
                        return Ok(None);
                    }
                    Ok(true) => {}
                    Err(error) => return Err(error),
                }
            }
            let delta = self.table.delta(self.index) as u64;
            let room = u128::MAX - *iter;
            let advance = (delta as u128).min(room) as u64;
            self.number.add_small(advance as u128)?;
            self.residue += advance;
            if self.residue >= MODULUS {
                self.residue -= MODULUS;
            }
            *iter += advance as u128;
            processed += advance as u128;
            self.next_residue = (self.next_residue + delta) % MODULUS;
            self.index += 1;
            if self.index == self.table.len() {
                self.index = 0;
            }
            if advance != delta || *iter == u128::MAX {
                advance_calendar_if_needed(cal, iter);
                tick = true;
                break;
            }
        }
        self.number.copy_to_shared(current);
        Ok(Some((processed, tick)))
    }
}

fn sieve_primes() -> Vec<u64> {
    let mut composite = vec![false; SIEVE_PRIME_LIMIT + 1];
    let mut primes = Vec::new();
    for n in 2..=SIEVE_PRIME_LIMIT {
        if composite[n] {
            continue;
        }
        if n >= 41 {
            primes.push(n as u64);
        }
        if n * n <= SIEVE_PRIME_LIMIT {
            for multiple in (n * n..=SIEVE_PRIME_LIMIT).step_by(n) {
                composite[multiple] = true;
            }
        }
    }
    primes
}

fn candidate_passes_filter(base: &EsBigUint, offset: u64, remainders: &[u64]) -> bool {
    let small = base.len == 1 && base.limbs[0].checked_add(offset).is_some_and(|n| n <= 4096);
    let divisors = FILTER_DIVISORS.get_or_init(|| {
        SIEVE_PRIMES
            .get_or_init(sieve_primes)
            .iter()
            .take(FILTER_PRIMES)
            .map(|&p| {
                let mut inv = 1u64;
                for _ in 0..6 {
                    inv = inv.wrapping_mul(2u64.wrapping_sub(p.wrapping_mul(inv)));
                }
                (p, inv, u64::MAX / p)
            })
            .collect()
    });
    for (&(p, inv, limit), &remainder) in divisors.iter().zip(remainders) {
        if (remainder + offset).wrapping_mul(inv) <= limit
            && !(small && base.limbs[0] + offset == p)
        {
            return false;
        }
    }
    true
}

#[cfg(test)]
fn sieve_candidate_bits(
    number: &EsBigUint,
    remainders: &[u64],
    bits: &mut [u64],
    last_offset: usize,
) {
    for (&prime, &remainder) in SIEVE_PRIMES
        .get_or_init(sieve_primes)
        .iter()
        .zip(remainders)
    {
        let mut index = if remainder == 0 {
            0
        } else {
            (prime - remainder) as usize
        };
        let prime_offset = if number.len == 1 && number.limbs[0] <= prime {
            Some((prime - number.limbs[0]) as usize)
        } else {
            None
        };
        while index <= last_offset {
            if Some(index) != prime_offset {
                bits[index / 64] &= !(1u64 << (index % 64));
            }
            index += prime as usize;
        }
    }
}

#[inline(always)]
fn add_residue(a: u64, b: u64) -> u64 {
    let sum = a + b;
    if sum >= MODULUS { sum - MODULUS } else { sum }
}

#[cfg(test)]
fn fill_candidate_window(
    table: &EsSieveTable,
    mut index: usize,
    residue: u64,
    next_residue: u64,
    base: &EsBigUint,
    remainders: &[u64],
    bits: &mut [u64],
    limit: u64,
    max_steps: usize,
    tick_boundary: bool,
) -> (usize, u64, u64, usize) {
    bits.fill(0);
    let mut offset = if next_residue >= residue {
        next_residue - residue
    } else {
        MODULUS - residue + next_residue
    };
    let mut steps = 0;
    while offset < limit || (tick_boundary && offset == limit && steps == 0) {
        bits[offset as usize / 64] |= 1u64 << (offset % 64);
        offset += table.delta(index) as u64;
        steps += 1;
        index += 1;
        if index == table.len() {
            index = 0;
        }
        if steps == max_steps {
            break;
        }
    }
    let span = if steps == max_steps && limit == WINDOW_LEN as u64 {
        offset
    } else {
        limit
    };
    let reduced_offset = if offset >= MODULUS {
        offset - MODULUS
    } else {
        offset
    };
    let next = add_residue(residue, reduced_offset);
    if limit != 0 || (tick_boundary && steps != 0) {
        let last = if tick_boundary && steps == 1 && span == limit && offset > limit {
            limit
        } else {
            limit - 1
        };
        sieve_candidate_bits(base, remainders, bits, last as usize);
    }
    (index, next, span, steps)
}

fn advance_calendar_if_needed(cal: &mut [u128; CALENDAR_DIGITS], iter: &mut u128) -> bool {
    if *iter != u128::MAX {
        return false;
    }
    *iter = 0;
    for value in cal {
        if *value < u128::MAX - 1 {
            *value += 1;
            return true;
        }
        *value = 0;
    }
    true
}

#[inline(always)]
#[cfg(test)]
fn locate_candidate(residue: u64, first_candidate: u64, deltas: &[u32]) -> (usize, u64) {
    let mut candidate = first_candidate;
    if residue <= candidate {
        return (0, candidate);
    }
    for (index, delta) in deltas.iter().enumerate() {
        candidate += *delta as u64;
        if residue <= candidate {
            return (index + 1, candidate);
        }
    }
    (deltas.len(), candidate)
}

#[inline(always)]
fn gcd(mut a: u64, mut b: u64) -> u64 {
    if a == 0 {
        return b;
    }
    if b == 0 {
        return a;
    }
    let shift = (a | b).trailing_zeros();
    a >>= a.trailing_zeros();
    loop {
        b >>= b.trailing_zeros();
        if a > b {
            std::mem::swap(&mut a, &mut b);
        }
        b = a.abs_diff(b);
        if b == 0 {
            return a << shift;
        }
    }
}

#[inline]
#[cfg(test)]
fn has_batch_factor(n: &EsBigUint) -> bool {
    if n.len == 1 && n.limbs[0] <= 127 {
        return false;
    }
    STREAM_PRIME_PRODUCTS
        .iter()
        .any(|&product| gcd(n.rem_u64(product), product) > 1)
}

fn generate_segment_into(
    segment_start: u64,
    segment_len: u64,
    deltas: &mut Vec<u32>,
    keep: &mut Vec<bool>,
) {
    let rules = SEGMENT_RULES.get_or_init(|| {
        SEGMENT_PRIMES
            .iter()
            .map(|&p| (p, 0))
            .chain(MORDELL_PAIRS.get_or_init(mordell_pairs).iter().copied())
            .map(|(modulus, target)| {
                let gcd = gcd(840, modulus);
                let stride = modulus / gcd;
                SegmentRule {
                    modulus,
                    target,
                    gcd,
                    stride,
                    inverse: inverse_mod((840 / gcd) % stride, stride),
                }
            })
            .collect()
    });
    let end = segment_start + segment_len;
    deltas.clear();
    let count = segment_len.div_ceil(840) as usize;
    keep.resize(count * BASE_RESIDUES.len(), true);
    keep.fill(true);
    let mut starts = [0u64; BASE_RESIDUES.len()];
    for (i, base) in BASE_RESIDUES.into_iter().enumerate() {
        let first = segment_start + ((base as u64 + 840 - segment_start % 840) % 840);
        starts[i] = first;
        for rule in rules {
            mark_congruence(&mut keep[i * count..(i + 1) * count], first, rule);
        }
    }
    let mut order = [0, 1, 2, 3, 4, 5];
    order.sort_unstable_by_key(|&i| starts[i]);
    for k in 0..count {
        for &i in &order {
            let r = starts[i] + k as u64 * 840;
            if r < end && keep[i * count + k] {
                deltas.push((r - segment_start) as u32);
            }
        }
    }
    let next_first = if end == MODULUS {
        MODULUS + first_segment_candidate(0)
    } else {
        first_segment_candidate(end)
    };
    let mut previous_offset = deltas.first().copied().unwrap_or(0) as u64;
    for i in 0..deltas.len().saturating_sub(1) {
        let next_offset = deltas[i + 1] as u64;
        deltas[i] = (next_offset - previous_offset) as u32;
        previous_offset = next_offset;
    }
    if let Some(last) = deltas.last_mut() {
        *last = u32::try_from(next_first - (segment_start + previous_offset))
            .expect("candidate gap exceeds u32");
    }
}

fn mark_congruence(keep: &mut [bool], first: u64, rule: &SegmentRule) {
    let rhs = (rule.target + rule.modulus - first % rule.modulus) % rule.modulus;
    if !rhs.is_multiple_of(rule.gcd) {
        return;
    }
    let reduced_rhs = rhs / rule.gcd;
    let start = ((reduced_rhs as u128 * rule.inverse as u128) % rule.stride as u128) as usize;
    let stride = rule.stride as usize;
    for index in (start..keep.len()).step_by(stride.max(1)) {
        keep[index] = false;
    }
}

fn inverse_mod(a: u64, modulus: u64) -> u64 {
    let (mut t, mut new_t) = (0i128, 1i128);
    let (mut r, mut new_r) = (modulus as i128, a as i128);
    while new_r != 0 {
        let q = r / new_r;
        (t, new_t) = (new_t, t - q * new_t);
        (r, new_r) = (new_r, r - q * new_r);
    }
    t.rem_euclid(modulus as i128) as u64
}

fn first_segment_candidate(segment_start: u64) -> u64 {
    let pairs = MORDELL_PAIRS.get_or_init(mordell_pairs);
    let mut start = segment_start;
    loop {
        let mut best = u64::MAX;
        for base in BASE_RESIDUES {
            let candidate = start + ((base as u64 + 840 - start % 840) % 840);
            if candidate < best
                && SEGMENT_PRIMES.iter().all(|p| !candidate.is_multiple_of(*p))
                && !mordell_filter(candidate, pairs)
            {
                best = candidate;
            }
        }
        if best != u64::MAX {
            return best;
        }
        start += 840;
    }
}

fn mordell_pairs() -> Vec<(u64, u64)> {
    let mut divisors = vec![1u64];
    for p in SMALL_PRIMES {
        let old_len = divisors.len();
        for i in 0..old_len {
            divisors.push(divisors[i] * p);
        }
    }
    let mut pairs = Vec::new();
    for &m in &divisors {
        if m > 1 && m % 4 == 3 {
            for &b in &divisors {
                if b > 1 && b % m == m - 1 {
                    pairs.push((b, (b - m % b) % b));
                }
            }
        }
    }
    pairs.extend(
        salle_mordell_certificates()
            .iter()
            .map(|&(b, r, _, _, _)| (b, r)),
    );
    pairs.sort_unstable();
    pairs.dedup();
    let all_pairs = pairs.clone();
    pairs.retain(|&(b2, forb2)| {
        !all_pairs
            .iter()
            .any(|&(b1, forb1)| b1 < b2 && b2 % b1 == 0 && forb2 % b1 == forb1)
    });
    pairs
}

fn salle_mordell_certificates() -> &'static [SalleCertificate] {
    SALLE_CERTIFICATES.get_or_init(|| {
        // For x = rad*t and d0 | rad², x²/d0 = (rad²/d0)*t².
        // Adding B = 4*rad*m changes t by m.
        let mut result = Vec::new();
        for m in (3u64..=5_000).step_by(4) {
            if !MODULUS.is_multiple_of(4 * m) {
                continue;
            }
            let allowed = MODULUS / (4 * m);
            let mut choices = vec![1u64];
            for prime in [2].into_iter().chain(SMALL_PRIMES) {
                if allowed.is_multiple_of(prime) {
                    let len = choices.len();
                    for i in 0..len {
                        let rad = choices[i] * prime;
                        if rad <= 20_000 {
                            choices.push(rad);
                        }
                    }
                }
            }
            for &rad in &choices {
                let b = 4 * rad * m;
                let base_gcd = gcd(b, 840);
                let mut divisors = vec![1u64];
                for prime in [2].into_iter().chain(SMALL_PRIMES) {
                    if rad.is_multiple_of(prime) {
                        let len = divisors.len();
                        for i in 0..len {
                            divisors.push(divisors[i] * prime);
                            divisors.push(divisors[i] * prime * prime);
                        }
                    }
                }
                for t in 0..m {
                    let r = (b - m + 4 * rad * t) % b;
                    if !BASE_RESIDUES
                        .iter()
                        .any(|&base| r % base_gcd == base as u64 % base_gcd)
                    {
                        continue;
                    }
                    let x = (r + m) / 4;
                    let n = r % m;
                    let x_mod = x % m;
                    for &d0 in &divisors {
                        let quotient = ((x as u128 * x as u128 / d0 as u128) % m as u128) as u64;
                        for a in 0..=2 {
                            if (n * x_mod + d0 * n.pow(a)).is_multiple_of(m)
                                && (n * x_mod + quotient * n.pow(2 - a)).is_multiple_of(m)
                            {
                                result.push((b, r, m, d0, a));
                                break;
                            }
                        }
                    }
                }
            }
        }
        result
    })
}

#[inline(always)]
fn mordell_filter(r: u64, pairs: &[(u64, u64)]) -> bool {
    pairs.iter().any(|&(b, forbidden)| r % b == forbidden)
}

fn is_probable_prime(n: &EsBigUint) -> Result<bool, ArithmeticError> {
    if n.len == 1 {
        return Ok(is_prime_u64(n.limbs[0]));
    }
    if n.limbs[0] & 1 == 0 {
        return Ok(false);
    }
    let mut minus_one = *n;
    minus_one.sub_assign(&EsBigUint::from_u64(1));
    let mut d = minus_one;
    let mut s = 0;
    while d.limbs[0] & 1 == 0 {
        d.shr(1);
        s += 1;
    }
    let ctx = MontgomeryCtx::new(n);
    let mont_minus_one = ctx.to_montgomery(&minus_one);
    for base in [
        2u64, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37, 41, 43, 47, 53,
    ] {
        let a = EsBigUint::from_u64(base);
        let mut x = ctx.mod_pow_montgomery(&a, &d);
        if x == ctx.one || x == mont_minus_one {
            continue;
        }
        let mut witness = true;
        for _ in 1..s {
            x = ctx.montgomery_mul(&x, &x);
            if x == mont_minus_one {
                witness = false;
                break;
            }
        }
        if witness {
            return Ok(false);
        }
    }
    Ok(true)
}

fn decompose_big(
    p: &EsBigUint,
    _divisor_residues: &mut Vec<(u64, u64)>,
    _next: &mut Vec<(u64, u64)>,
    _p_powers: &mut Vec<u64>,
    factors: &mut Vec<(u64, u32)>,
    divisors: &mut Vec<u128>,
) -> Result<bool, ArithmeticError> {
    if p.len == 1 {
        return decompose_u64_deep(p.limbs[0], divisors);
    }
    if p.limbs[0] & 3 == 3 {
        return Ok(true);
    }

    // At most one distinct factor per bit, plus the opaque cofactor.
    if factors.capacity() < ES_LIMBS * 64 + 1 {
        factors.reserve(ES_LIMBS * 64 + 1 - factors.len());
    }
    let small_primes = SIEVE_PRIMES.get_or_init(sieve_primes);
    let mut x = *p;
    x.add_small(3)?;
    x.shr(2);
    for m in (3u64..=10_000_000).step_by(4) {
        if p.len == ES_LIMBS
            && p.limbs[1..].iter().all(|&limb| limb == u64::MAX)
            && m > u64::MAX - p.limbs[0]
        {
            return Err(ArithmeticError::Overflow);
        }
        let p_mod_m = p.rem_u64(m);
        let inv4_mod_m = (m + 1) / 4;
        let x_mod_m = p_mod_m * inv4_mod_m % m;
        let q_mod_m = p_mod_m * x_mod_m % m;
        let p_powers = [1, p_mod_m, p_mod_m * p_mod_m % m];
        let x_sq = x_mod_m * x_mod_m % m;
        let matches = |d: u64, quotient: u64| {
            (0..=2).any(|power| {
                (q_mod_m + d * p_powers[power] % m).is_multiple_of(m)
                    && (q_mod_m + quotient * p_powers[2 - power] % m).is_multiple_of(m)
            })
        };
        if matches(1, x_sq) {
            return Ok(true);
        }
        for prime in PRIMES_UNDER_256 {
            let d = prime % m;
            if !(0..=2).any(|power| {
                (q_mod_m + d * p_powers[power] % m).is_multiple_of(m)
                    || (q_mod_m + d * d % m * p_powers[power] % m).is_multiple_of(m)
            }) {
                continue;
            }
            let rem = x.rem_u64(prime * m);
            if rem % prime != 0 {
                continue;
            }
            let quotient = rem / prime;
            let square = quotient * quotient % m;
            if matches(d, square * d % m) || matches(d * d % m, square) {
                return Ok(true);
            }
        }
        let residual = factor_big_small_with_primes(x, factors, small_primes);
        if residual.cmp(&EsBigUint::from_u64(1)) != std::cmp::Ordering::Equal {
            // Keep the remaining cofactor as an opaque factor. Its exact
            // factorization is unnecessary for the three whole-cofactor cases.
            factors.push((residual.rem_u64(m), 1));
        }
        let mut factor_powers = [0u64; ES_LIMBS * 192 + 3];
        let mut offsets = [0usize; ES_LIMBS * 64 + 2];
        for (i, &(prime, exponent)) in factors.iter().enumerate() {
            let start = offsets[i];
            factor_powers[start] = 1;
            for power in 1..=2 * exponent as usize {
                factor_powers[start + power] = factor_powers[start + power - 1] * (prime % m) % m;
            }
            offsets[i + 1] = start + 2 * exponent as usize + 1;
        }
        if divisor_residue_search(
            m,
            factors,
            &factor_powers,
            &offsets,
            0,
            1,
            1,
            q_mod_m,
            &p_powers,
        ) {
            return Ok(true);
        }
        x.add_small(1)?;
    }
    Err(ArithmeticError::SearchLimit)
}

fn divisor_residue_search(
    m: u64,
    factors: &[(u64, u32)],
    factor_powers: &[u64],
    offsets: &[usize],
    index: usize,
    d: u64,
    quotient: u64,
    q: u64,
    powers: &[u64; 3],
) -> bool {
    if index == factors.len() {
        return (0..=2).any(|power| {
            (q + d * powers[power] % m).is_multiple_of(m)
                && (q + quotient * powers[2 - power] % m).is_multiple_of(m)
        });
    }
    let (_, exponent) = factors[index];
    let start = offsets[index];
    for e in 0..=2 * exponent {
        if divisor_residue_search(
            m,
            factors,
            factor_powers,
            offsets,
            index + 1,
            d * factor_powers[start + e as usize] % m,
            quotient * factor_powers[start + (2 * exponent - e) as usize] % m,
            q,
            powers,
        ) {
            return true;
        }
    }
    false
}

#[cfg(test)]
fn enumerate_divisor_residues(
    m: u64,
    factors: &[(u64, u32)],
    divisor_residues: &mut Vec<(u64, u64)>,
    next: &mut Vec<(u64, u64)>,
    p_powers: &mut Vec<u64>,
) {
    divisor_residues.clear();
    divisor_residues.push((1, 1));
    for &(prime, exponent) in factors {
        let old_len = divisor_residues.len();
        p_powers.clear();
        p_powers.resize(2 * exponent as usize + 1, 1);
        for index in 1..p_powers.len() {
            p_powers[index] = p_powers[index - 1] * (prime % m) % m;
        }
        next.clear();
        next.reserve(
            old_len
                .saturating_mul(p_powers.len())
                .saturating_sub(next.capacity()),
        );
        for &(d_mod, quotient_mod) in divisor_residues.iter() {
            for d_exp in 0..=(2 * exponent as usize) {
                next.push((
                    d_mod * p_powers[d_exp] % m,
                    quotient_mod * p_powers[2 * exponent as usize - d_exp] % m,
                ));
            }
        }
        next.sort_unstable();
        next.dedup();
        std::mem::swap(divisor_residues, next);
    }
}

#[inline]
fn montgomery_mul(a: u64, b: u64, n: u64, neg_inv: u64) -> u64 {
    let product = a as u128 * b as u128;
    let multiplier = (product as u64).wrapping_mul(neg_inv);
    let (sum, carry) = product.overflowing_add(multiplier as u128 * n as u128);
    let upper = (sum >> 64) as u64;
    // The quotient can have a 65th bit when n is close to u64::MAX.
    let reduced = upper.wrapping_sub(n);
    if carry | (upper >= n) { reduced } else { upper }
}

fn is_prime_u64(n: u64) -> bool {
    if n <= 251 {
        return PRIMES_UNDER_256.binary_search(&n).is_ok();
    }
    if n & 1 == 0 {
        return false;
    }
    let mut d = n - 1;
    let s = d.trailing_zeros();
    d >>= s;
    let mut inv = 1u64;
    for _ in 0..6 {
        inv = inv.wrapping_mul(2u64.wrapping_sub(n.wrapping_mul(inv)));
    }
    let neg_inv = inv.wrapping_neg();
    let remainder = u64::MAX % n;
    let one = if remainder == n - 1 { 0 } else { remainder + 1 };
    let minus_one = n - one;
    let mut r2 = None;
    let bases: &[u64] = if n < 2_152_302_898_747 {
        &[2, 3, 5, 7, 11]
    } else if n < 341_550_071_728_321 {
        &[2, 3, 5, 7, 11, 13, 17]
    } else {
        &[2, 325, 9375, 28178, 450775, 9780504, 1795265022]
    };
    for &a in bases {
        let mut x = if a == 2 {
            let mut x = if one >= n - one {
                one - (n - one)
            } else {
                one + one
            };
            for bit in (0..(63 - d.leading_zeros())).rev() {
                x = montgomery_mul(x, x, n, neg_inv);
                if d & (1u64 << bit) != 0 {
                    x = if x >= n - x { x - (n - x) } else { x + x };
                }
            }
            x
        } else {
            let a = a % n;
            if a == 0 {
                continue;
            }
            let r2 = *r2.get_or_insert_with(|| (one as u128 * one as u128 % n as u128) as u64);
            let mut base = montgomery_mul(a, r2, n, neg_inv);
            let mut exponent = d;
            let mut x = one;
            while exponent != 0 {
                if exponent & 1 != 0 {
                    x = montgomery_mul(x, base, n, neg_inv);
                }
                base = montgomery_mul(base, base, n, neg_inv);
                exponent >>= 1;
            }
            x
        };
        if x == one || x == minus_one {
            continue;
        }
        let mut witness = true;
        for _ in 1..s {
            x = montgomery_mul(x, x, n, neg_inv);
            if x == minus_one {
                witness = false;
                break;
            }
        }
        if witness {
            return false;
        }
    }
    true
}

#[cfg(test)]
fn decompose_u64(p: u64) -> Result<bool, ArithmeticError> {
    decompose_u64_deep(p, &mut Vec::new())
}

fn decompose_u64_fast(
    p: u64,
    m_limit: u64,
    divisors: &mut Vec<u128>,
) -> Result<bool, ArithmeticError> {
    decompose_u64_with_limit(p, 3, m_limit, divisors)
}

fn decompose_u64_deep(p: u64, divisors: &mut Vec<u128>) -> Result<bool, ArithmeticError> {
    match decompose_u64_fast(p, FAST_DECOMPOSITION_M_LIMIT, divisors) {
        Ok(true) => return Ok(true),
        Ok(false) => return Ok(false),
        Err(ArithmeticError::SearchLimit) => {}
        Err(error) => return Err(error),
    }
    decompose_u64_with_limit(p, FAST_DECOMPOSITION_M_LIMIT + 4, 10_000_000, divisors)
}

fn decompose_u64_with_limit(
    p: u64,
    m_start: u64,
    m_limit: u64,
    fallback_divisors: &mut Vec<u128>,
) -> Result<bool, ArithmeticError> {
    if p < 2 {
        return Ok(false);
    }
    if p == 2 || p == 3 {
        return Ok(true);
    }
    if p % 4 == 3 {
        return Ok(true);
    }
    if p % 4 != 1 {
        return Ok(false);
    }
    let small_primes = PRIMES_UNDER_2001.get_or_init(|| {
        let mut composite = [false; 2001];
        let mut primes = Vec::new();
        for n in 2..=2000 {
            if !composite[n] {
                if n != 2 {
                    let prime = n as u64;
                    let mut inverse = 1u64;
                    for _ in 0..6 {
                        inverse =
                            inverse.wrapping_mul(2u64.wrapping_sub(prime.wrapping_mul(inverse)));
                    }
                    primes.push((prime, inverse, u64::MAX / prime));
                }
                if n <= 44 {
                    for multiple in (n * n..=2000).step_by(n) {
                        composite[multiple] = true;
                    }
                }
            }
        }
        primes
    });
    for m in (m_start..=m_limit.min(63)).step_by(4) {
        let x = (p >> 2) + (m >> 2) + ((p & 3) + (m & 3)) / 4;
        if m <= 31 {
            let q = p as u128 * x as u128;
            let p_mod_m = p % m;
            let q_mod_m = p_mod_m * (x % m) % m;
            let p_factors = [1, p as u128, p as u128 * p as u128];
            let p_mod_powers = [1, p_mod_m, p_mod_m.pow(2) % m];
            for (rad, sq_factor) in [
                (1u64, 1u64),
                (2, 2),
                (2, 1),
                (3, 3),
                (3, 1),
                (4, 4),
                (4, 2),
                (4, 1),
                (5, 5),
                (5, 1),
                (6, 6),
                (6, 3),
                (6, 2),
                (6, 1),
            ] {
                if !x.is_multiple_of(rad) {
                    continue;
                }
                let d0 = rad * rad / sq_factor;
                let qx = x / rad % m;
                let quotient = qx * qx * sq_factor % m;
                for power in 0..=2 {
                    let Some(d) = (d0 as u128).checked_mul(p_factors[power]) else {
                        continue;
                    };
                    if d <= q
                        && (q_mod_m + d0 % m * p_mod_powers[power] % m).is_multiple_of(m)
                        && (q_mod_m + quotient * p_mod_powers[2 - power] % m).is_multiple_of(m)
                    {
                        return Ok(true);
                    }
                }
            }
        }
        let mut residual = x;
        let mut factors = [(0u64, 0u32); 16];
        let mut count = 0;
        if residual != 0 {
            let exponent = residual.trailing_zeros();
            if exponent != 0 {
                residual >>= exponent;
                factors[count] = (2, exponent);
                count += 1;
            }
        }
        for &(prime, inverse, limit) in small_primes {
            if prime * prime > residual {
                if residual > 1 && residual <= 2000 {
                    factors[count] = (residual, 1);
                    count += 1;
                }
                break;
            }
            if residual.wrapping_mul(inverse) <= limit {
                let mut exponent = 0;
                while residual.wrapping_mul(inverse) <= limit {
                    residual = residual.wrapping_mul(inverse);
                    exponent += 1;
                }
                factors[count] = (prime, exponent);
                count += 1;
            }
        }
        let x_sq = x as u128 * x as u128;
        if decompose_u64_divisor_fallback(
            p,
            m,
            x,
            x_sq,
            p as u128 * x as u128,
            &factors[..count],
            fallback_divisors,
        )? {
            return Ok(true);
        }
    }
    for m in (m_start..=m_limit).step_by(4) {
        let x = (p >> 2) + (m >> 2) + ((p & 3) + (m & 3)) / 4;
        let q = p as u128 * x as u128;
        let x_sq = x as u128 * x as u128;
        let p_mod_m = p % m;
        let q_mod_m = p_mod_m * (x % m) % m;
        let p_factors = [1, p as u128, (p as u128) * (p as u128)];
        let p_mod_powers = [1, p_mod_m, p_mod_m.pow(2) % m];
        let x_mod_m = x % m;
        for power in 0..=2 {
            if p_factors[power] <= q
                && (q_mod_m + p_mod_powers[power]).is_multiple_of(m)
                && (q_mod_m + p_mod_powers[2 - power] * (x_mod_m * x_mod_m % m) % m)
                    .is_multiple_of(m)
            {
                return Ok(true);
            }
        }
        for prime in PRIMES_UNDER_256 {
            if !x.is_multiple_of(prime) {
                continue;
            }
            for d0 in [prime, prime * prime] {
                let d0_mod_m = d0 % m;
                for power in 0..=2 {
                    let Some(d) = (d0 as u128).checked_mul(p_factors[power]) else {
                        continue;
                    };
                    if d > q || !(q_mod_m + d0_mod_m * p_mod_powers[power] % m).is_multiple_of(m) {
                        continue;
                    }
                    let qx = x / prime % m;
                    let quotient = qx * qx % m * if d0 == prime { prime % m } else { 1 } % m;
                    if (q_mod_m + quotient * p_mod_powers[2 - power] % m).is_multiple_of(m) {
                        return Ok(true);
                    }
                }
            }
        }
        let (factors, factor_count) = factor_u64_small(x);
        let mut divisors = [0u128; DIVISOR_STACK_CAPACITY];
        divisors[0] = 1;
        let mut divisor_count = 1;
        let mut overflowed = false;
        for &(prime, exponent) in &factors[..factor_count] {
            let old_len = divisor_count;
            let mut power = 1u128;
            for _ in 0..(2 * exponent) {
                let Some(next_power) = power.checked_mul(prime as u128) else {
                    return Err(ArithmeticError::Overflow);
                };
                power = next_power;
                for i in 0..old_len {
                    if let Some(value) = divisors[i].checked_mul(power) {
                        if divisor_count == DIVISOR_STACK_CAPACITY {
                            overflowed = true;
                            break;
                        }
                        divisors[divisor_count] = value;
                        divisor_count += 1;
                    }
                }
                if overflowed {
                    break;
                }
            }
            if overflowed {
                break;
            }
        }
        if overflowed {
            if decompose_u64_divisor_fallback(
                p,
                m,
                x,
                x_sq,
                q,
                &factors[..factor_count],
                fallback_divisors,
            )? {
                return Ok(true);
            }
            continue;
        }
        if decompose_u64_check_divisors(p, m, x, x_sq, q, &divisors[..divisor_count]) {
            return Ok(true);
        }
    }
    // The bounded fast search is not a proof of non-existence.
    Err(ArithmeticError::SearchLimit)
}

fn decompose_u64_divisor_fallback(
    p: u64,
    m: u64,
    x: u64,
    x_sq: u128,
    q: u128,
    factors: &[(u64, u32)],
    divisors: &mut Vec<u128>,
) -> Result<bool, ArithmeticError> {
    divisors.clear();
    divisors.push(1);
    for &(prime, exponent) in factors {
        let old_len = divisors.len();
        let mut power = 1u128;
        for _ in 0..(2 * exponent) {
            let Some(next_power) = power.checked_mul(prime as u128) else {
                return Err(ArithmeticError::Overflow);
            };
            power = next_power;
            for index in 0..old_len {
                if let Some(value) = divisors[index].checked_mul(power) {
                    divisors.push(value);
                }
            }
        }
    }
    Ok(decompose_u64_check_divisors(p, m, x, x_sq, q, divisors))
}

fn decompose_u64_check_divisors(
    p: u64,
    m: u64,
    x: u64,
    x_sq: u128,
    q: u128,
    divisors: &[u128],
) -> bool {
    let p_mod_m = p % m;
    let q_mod_m = p_mod_m * (x % m) % m;
    let p_factors = [1, p as u128, (p as u128) * (p as u128)];
    let p_mod_powers = [1 % m, p_mod_m, p_mod_m.pow(2) % m];
    for &d0 in divisors.iter() {
        let quotient_mod_m = if x_sq <= u64::MAX as u128 {
            (x_sq as u64 / d0 as u64) % m
        } else {
            ((x_sq / d0) % m as u128) as u64
        };
        for p_power in 0..=2 {
            let Some(d) = d0.checked_mul(p_factors[p_power]) else {
                continue;
            };
            if d > q || !(q_mod_m + (d % m as u128) as u64).is_multiple_of(m) {
                continue;
            }
            if (q_mod_m + p_mod_powers[2 - p_power] * quotient_mod_m % m).is_multiple_of(m) {
                return true;
            }
        }
    }
    false
}

fn factor_u64_small(n: u64) -> ([(u64, u32); 16], usize) {
    let mut factors = [(0u64, 0u32); 16];
    let mut len = 0;
    let mut residual = n;
    if residual < 2 {
        return (factors, len);
    }
    for &prime in &PRIMES_UNDER_256 {
        if residual.is_multiple_of(prime) {
            let mut exponent = 0;
            while residual.is_multiple_of(prime) {
                residual /= prime;
                exponent += 1;
            }
            factors[len] = (prime, exponent);
            len += 1;
        }
        if residual == 1 {
            return (factors, len);
        }
    }
    if is_prime_u64(residual) {
        factors[len] = (residual, 1);
        return (factors, len + 1);
    }
    let mut prime_factors = [0; 64];
    let mut prime_count = 0;
    factor_u64_rho(residual, &mut prime_factors, &mut prime_count);
    prime_factors[..prime_count].sort_unstable();
    for &prime in &prime_factors[..prime_count] {
        if len > 0 && factors[len - 1].0 == prime {
            factors[len - 1].1 += 1;
        } else {
            factors[len] = (prime, 1);
            len += 1;
        }
    }
    factors[..len].sort_unstable_by_key(|&(prime, _)| prime);
    (factors, len)
}

#[cfg(test)]
fn factor_big_small(n: EsBigUint, factors: &mut Vec<(u64, u32)>) -> EsBigUint {
    factor_big_small_with_primes(n, factors, SIEVE_PRIMES.get_or_init(sieve_primes))
}

fn factor_big_small_with_primes(
    n: EsBigUint,
    factors: &mut Vec<(u64, u32)>,
    small_primes: &[u64],
) -> EsBigUint {
    let mut residual = n;
    factors.clear();
    for p in PRIMES_UNDER_256.into_iter().chain(
        small_primes
            .iter()
            .copied()
            .filter(|&p| p > 251 && p <= 1_000),
    ) {
        let mut exponent = 0;
        while residual.try_div_small(p) {
            exponent += 1;
        }
        if exponent != 0 {
            factors.push((p, exponent));
        }
    }
    if residual.len == 1 {
        let value = residual.limbs[0];
        if value > 1 && !is_prime_u64(value) {
            let mut small = [0; 64];
            let mut small_count = 0;
            factor_u64_rho(value, &mut small, &mut small_count);
            small[..small_count].sort_unstable();
            for &prime in &small[..small_count] {
                if let Some((_, exponent)) = factors.iter_mut().find(|(p, _)| *p == prime) {
                    *exponent += 1;
                } else {
                    factors.push((prime, 1));
                }
            }
            residual = EsBigUint::from_u64(1);
        }
    }
    residual
}

fn factor_u64_rho(n: u64, factors: &mut [u64; 64], len: &mut usize) {
    if n == 1 {
        return;
    }
    for &prime in &PRIMES_UNDER_256 {
        if n != prime && n.is_multiple_of(prime) {
            factors[*len] = prime;
            *len += 1;
            factor_u64_rho(n / prime, factors, len);
            return;
        }
    }
    if is_prime_u64(n) {
        factors[*len] = n;
        *len += 1;
        return;
    }
    let mut inv = 1u64;
    for _ in 0..6 {
        inv = inv.wrapping_mul(2u64.wrapping_sub(n.wrapping_mul(inv)));
    }
    let neg_inv = inv.wrapping_neg();
    let one = ((1u128 << 64) % n as u128) as u64;
    let r2 = mod_mul(one, one, n);
    let two = montgomery_mul(2, r2, n, neg_inv);
    let mut c = 1u64;
    loop {
        let (mut x, mut y, mut divisor) = (two, two, 1u64);
        let c_mod = montgomery_mul(c % n, r2, n, neg_inv);
        while divisor == 1 {
            let step = |value| {
                let square = montgomery_mul(value, value, n, neg_inv);
                if square >= n - c_mod {
                    square - (n - c_mod)
                } else {
                    square + c_mod
                }
            };
            x = step(x);
            y = step(step(y));
            divisor = gcd(x.abs_diff(y), n);
        }
        if divisor != n {
            factor_u64_rho(divisor, factors, len);
            factor_u64_rho(n / divisor, factors, len);
            return;
        }
        c = c.wrapping_add(1);
    }
}

fn mod_mul(a: u64, b: u64, modulus: u64) -> u64 {
    debug_assert!(modulus > 0 && a < modulus && b < modulus);
    ((a as u128 * b as u128) % modulus as u128) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_gcd_matches_euclid() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        for (mut a, mut b) in [(0, 0), (0, u64::MAX), (1 << 63, 1 << 62)]
            .into_iter()
            .chain((0..10_000).map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                (seed, seed.rotate_left(27))
            }))
        {
            let actual = gcd(a, b);
            while b != 0 {
                (a, b) = (b, a % b);
            }
            assert_eq!(actual, a);
        }
    }

    #[test]
    fn montgomery_matches_reference_at_limb_boundaries() {
        let mut seed = 0x92d6_8ca2_489b_efd1u64;
        for len in 1..=16 {
            for kind in 0..3 {
                let mut limbs = [u64::MAX; ES_LIMBS];
                if kind == 1 {
                    limbs[..len].fill(0);
                    limbs[0] = if len == 1 { 3 } else { 1 };
                    limbs[len - 1] |= 1;
                } else if kind == 2 {
                    for limb in &mut limbs[..len] {
                        seed ^= seed << 13;
                        seed ^= seed >> 7;
                        seed ^= seed << 17;
                        *limb = seed;
                    }
                    limbs[0] |= 1;
                    limbs[len - 1] |= 1u64 << 63;
                }
                let modulus = EsBigUint::from_limbs(&limbs[..len]);
                let ctx = MontgomeryCtx::new(&modulus);
                assert_eq!(ctx.n0_inv.wrapping_mul(modulus.limbs[0]), u64::MAX);
                let mut reference_r2 = EsBigUint::from_u64(1);
                for _ in 0..64 * len {
                    reference_r2 = reference_r2.add_mod(&reference_r2, &modulus).unwrap();
                }
                assert_eq!(ctx.one, reference_r2, "len={len}, kind={kind}");
                for _ in 0..64 * len {
                    reference_r2 = reference_r2.add_mod(&reference_r2, &modulus).unwrap();
                }
                assert_eq!(ctx.r2, reference_r2, "len={len}, kind={kind}");
                let mut minus_one = modulus;
                minus_one.sub_assign(&EsBigUint::from_u64(1));
                let mut half = modulus;
                half.shr(1);
                let values = [
                    EsBigUint::from_u64(0),
                    EsBigUint::from_u64(1),
                    half,
                    minus_one,
                ];
                for a in values {
                    let am = ctx.to_montgomery(&a);
                    assert_eq!(ctx.montgomery_mul(&am, &EsBigUint::from_u64(1)), a);
                    for b in values {
                        let bm = ctx.to_montgomery(&b);
                        let product = ctx.montgomery_mul(&am, &bm);
                        assert!(product < modulus);
                        assert_eq!(
                            ctx.montgomery_mul(&product, &EsBigUint::from_u64(1)),
                            EsBigUint::mul_mod(&a, &b, &modulus).unwrap(),
                            "len={len}, kind={kind}"
                        );
                    }
                }
                for exponent in [0, 1, 2, 17, 257] {
                    let exponent = EsBigUint::from_u64(exponent);
                    let result = ctx.mod_pow_montgomery(&minus_one, &exponent);
                    assert_eq!(
                        ctx.montgomery_mul(&result, &EsBigUint::from_u64(1)),
                        EsBigUint::mod_pow(&minus_one, &exponent, &modulus).unwrap(),
                        "len={len}, kind={kind}, exp={exponent:?}"
                    );
                }
                for _ in 0..8 {
                    let mut random = [0u64; ES_LIMBS];
                    for limb in &mut random[..len] {
                        seed ^= seed << 13;
                        seed ^= seed >> 7;
                        seed ^= seed << 17;
                        *limb = seed;
                    }
                    // Clearing the top limb guarantees reduction for every k > 1.
                    if len > 1 {
                        random[len - 1] = 0;
                    } else {
                        random[0] %= modulus.limbs[0];
                    }
                    let mut a = EsBigUint::from_limbs(&random[..len]);
                    while a.len > 1 && a.limbs[a.len - 1] == 0 {
                        a.len -= 1;
                    }
                    let am = ctx.to_montgomery(&a);
                    let product = ctx.montgomery_mul(&am, &am);
                    assert_eq!(
                        ctx.montgomery_mul(&product, &EsBigUint::from_u64(1)),
                        EsBigUint::mul_mod(&a, &a, &modulus).unwrap(),
                        "len={len}, kind={kind}"
                    );
                }
                let exp = EsBigUint::from_limbs(&[0x8000_0000_0000_0101, 1]);
                let result = ctx.mod_pow_montgomery(&half, &exp);
                assert_eq!(
                    ctx.montgomery_mul(&result, &EsBigUint::from_u64(1)),
                    EsBigUint::mod_pow(&half, &exp, &modulus).unwrap(),
                    "len={len}, kind={kind}"
                );
            }
        }
    }

    #[test]
    fn multilimb_primality_checks_early_and_later_witnesses() {
        let convert = |n: u128| EsBigUint::from_limbs(&[n as u64, (n >> 64) as u64]);
        let prime = 18_446_744_073_709_551_629u128;
        assert_eq!(is_probable_prime(&convert(prime)), Ok(true));
        assert_eq!(is_probable_prime(&convert(prime * 2)), Ok(false));
        assert_eq!(is_probable_prime(&convert(prime * 59)), Ok(false));
        // This composite passes strong Miller-Rabin for bases through 37, but not 41.
        let pseudoprime = convert(318_665_857_834_031_151_167_461);
        let mut d = pseudoprime;
        d.sub_assign(&EsBigUint::from_u64(1));
        let minus_one = d;
        let mut s = 0;
        while d.limbs[0] & 1 == 0 {
            d.shr(1);
            s += 1;
        }
        let ctx = MontgomeryCtx::new(&pseudoprime);
        let minus_one = ctx.to_montgomery(&minus_one);
        let mut x = ctx.mod_pow_montgomery(&EsBigUint::from_u64(2), &d);
        let mut passes_base_two = x == ctx.one || x == minus_one;
        for _ in 1..s {
            x = ctx.montgomery_mul(&x, &x);
            passes_base_two |= x == minus_one;
        }
        assert!(passes_base_two);
        assert_eq!(is_probable_prime(&pseudoprime), Ok(false));
    }

    #[test]
    fn candidate_windows_match_stepwise_filter_at_boundaries() {
        let starts = [
            EsBigUint::from_u64(0),
            EsBigUint::from_u64(MODULUS - 2_000),
            EsBigUint::from_u64(u64::MAX - 2_000),
            EsBigUint::from_limbs(&[u64::MAX - 2_000, u64::MAX, 1]),
        ];
        let pairs = MORDELL_PAIRS.get_or_init(mordell_pairs);
        for base in starts {
            let mut shared = BigUint::from_u128(0);
            base.copy_to_shared(&mut shared);
            let engine = ErdosStraussEngine::new(&shared);
            let mut bits = [0u64; 4096 / 64];
            let remainders: Vec<_> = SIEVE_PRIMES
                .get_or_init(sieve_primes)
                .iter()
                .map(|&p| base.rem_u64(p))
                .collect();
            fill_candidate_window(
                engine.table,
                engine.index,
                engine.residue,
                engine.next_residue,
                &base,
                &remainders,
                &mut bits,
                4096,
                65_536,
                false,
            );
            for offset in 0..4096 {
                let residue = (engine.residue + offset as u64) % MODULUS;
                let allowed = BASE_RESIDUES.contains(&(residue as usize % 840))
                    && SEGMENT_PRIMES.iter().all(|p| residue % p != 0)
                    && !mordell_filter(residue, pairs);
                let mut candidate = base;
                candidate.add_small(offset as u128).unwrap();
                let expected = allowed
                    && SIEVE_PRIMES
                        .get_or_init(sieve_primes)
                        .iter()
                        .all(|&p| candidate == EsBigUint::from_u64(p) || candidate.rem_u64(p) != 0);
                assert_eq!(
                    (bits[offset / 64] >> (offset % 64)) & 1 != 0,
                    expected,
                    "base={base:?}, offset={offset}"
                );
            }
        }
    }

    #[test]
    fn register_filter_matches_trial_division() {
        for base in [
            EsBigUint::from_u64(0),
            EsBigUint::from_u64(MODULUS - 2_000),
            EsBigUint::from_u64(u64::MAX - 2_000),
            EsBigUint::from_limbs(&[u64::MAX - 2_000, u64::MAX, 1]),
        ] {
            let primes = SIEVE_PRIMES.get_or_init(sieve_primes);
            let remainders: Vec<_> = primes
                .iter()
                .take(FILTER_PRIMES)
                .map(|&p| base.rem_u64(p))
                .collect();
            for offset in 0..4096 {
                let mut candidate = base;
                candidate.add_small(offset).unwrap();
                let expected = primes
                    .iter()
                    .take(FILTER_PRIMES)
                    .all(|&p| candidate == EsBigUint::from_u64(p) || candidate.rem_u64(p) != 0);
                assert_eq!(
                    candidate_passes_filter(&base, offset as u64, &remainders),
                    expected,
                    "base={base:?}, offset={offset}"
                );
            }
        }
    }

    #[test]
    fn cached_remainders_follow_windows() {
        for start in [
            EsBigUint::from_u64(u64::MAX - 10),
            EsBigUint::from_limbs(&[u64::MAX - 10, u64::MAX, 1]),
        ] {
            let mut shared = BigUint::from_u128(0);
            start.copy_to_shared(&mut shared);
            let mut engine = ErdosStraussEngine::new(&shared);
            for span in [WINDOW_LEN as u64, 1, 12345, WINDOW_LEN as u64] {
                engine.number.add_small(span as u128).unwrap();
                engine.update_filter_remainders(span);
                for (&prime, &remainder) in SIEVE_PRIMES
                    .get_or_init(sieve_primes)
                    .iter()
                    .zip(&engine.base_remainders)
                {
                    assert_eq!(remainder, engine.number.rem_u64(prime));
                }
            }
        }
    }

    #[test]
    fn windowed_calendar_exact_candidate_boundaries() {
        let current = BigUint::from_u128(6_418_668_908_089);
        let reference = ErdosStraussEngine::new(&current);
        let distance = if reference.next_residue >= reference.residue {
            reference.next_residue - reference.residue
        } else {
            MODULUS - reference.residue + reference.next_residue
        };
        for room in [
            0,
            distance.saturating_sub(1),
            distance,
            distance + 1,
            WINDOW_LEN as u64 - 1,
            WINDOW_LEN as u64,
            WINDOW_LEN as u64 + 1,
        ] {
            let mut fast = ErdosStraussEngine::new(&current);
            let mut slow = ErdosStraussEngine::new(&current);
            let (mut a, mut b) = (current, current);
            let (mut ca, mut cb) = ([0; CALENDAR_DIGITS], [0; CALENDAR_DIGITS]);
            let (mut ia, mut ib) = (u128::MAX - room as u128, u128::MAX - room as u128);
            assert_eq!(
                fast.process_batch(&mut ca, &mut ia, &mut a),
                slow.process_batch_general(&mut cb, &mut ib, &mut b),
                "room={room}"
            );
            assert_eq!(
                (a, ca, ia, fast.index, fast.next_residue, fast.residue),
                (b, cb, ib, slow.index, slow.next_residue, slow.residue),
                "room={room}"
            );
        }
    }

    #[test]
    fn absolute_sieve_preserves_small_primes_and_matches_trial_division() {
        for start in [
            0u64,
            37,
            65_000,
            MODULUS - 2_000,
            6_418_668_908_089,
            u64::MAX - 4_000,
        ] {
            let len = 4_000usize;
            let mut bits = vec![u64::MAX; len.div_ceil(64)];
            let base = EsBigUint::from_u64(start);
            let remainders: Vec<_> = SIEVE_PRIMES
                .get_or_init(sieve_primes)
                .iter()
                .map(|&p| base.rem_u64(p))
                .collect();
            sieve_candidate_bits(&base, &remainders, &mut bits, len - 1);
            for offset in 0..len {
                let value = start as u128 + offset as u128;
                let expected = SIEVE_PRIMES
                    .get_or_init(sieve_primes)
                    .iter()
                    .all(|&prime| value == prime as u128 || !value.is_multiple_of(prime as u128));
                assert_eq!(
                    (bits[offset / 64] >> (offset % 64)) & 1 != 0,
                    expected,
                    "start={start}, offset={offset}"
                );
            }
        }
        let start = EsBigUint::from_limbs(&[u64::MAX - 50, u64::MAX, 1]);
        let mut bits = vec![u64::MAX; 4];
        let remainders: Vec<_> = SIEVE_PRIMES
            .get_or_init(sieve_primes)
            .iter()
            .map(|&p| start.rem_u64(p))
            .collect();
        sieve_candidate_bits(&start, &remainders, &mut bits, 255);
        for offset in 0..256 {
            let expected = SIEVE_PRIMES
                .get_or_init(sieve_primes)
                .iter()
                .all(|&prime| !(start.rem_u64(prime) + offset as u64).is_multiple_of(prime));
            assert_eq!((bits[offset / 64] >> (offset % 64)) & 1 != 0, expected);
        }
    }

    #[test]
    fn residual_divisor_pairs_are_complementary() {
        let (mut pairs, mut next, mut powers) = (Vec::new(), Vec::new(), Vec::new());
        enumerate_divisor_residues(101, &[(2, 1), (7, 1)], &mut pairs, &mut next, &mut powers);
        let mut expected = Vec::new();
        for a in 0..=2 {
            for b in 0..=2 {
                let d = 2u64.pow(a) * 7u64.pow(b);
                expected.push((d % 101, (196 / d) % 101));
            }
        }
        expected.sort_unstable();
        expected.dedup();
        assert_eq!(pairs, expected);
    }

    #[test]
    fn division_and_incremental_residues_match_reference() {
        for value in [
            EsBigUint::from_limbs(&[u64::MAX, 1]),
            EsBigUint::from_limbs(&[u64::MAX; ES_LIMBS]),
        ] {
            for divisor in [2, 3, 251, 997, 16_384] {
                let mut quotient = value;
                let divisible = value.rem_u64(divisor) == 0;
                assert_eq!(quotient.try_div_small(divisor), divisible);
                let mut expected = value;
                if divisible {
                    expected.div_small(divisor);
                }
                assert_eq!(quotient, expected);
            }
        }
        for p in [
            EsBigUint::from_limbs(&[1, 1]),
            EsBigUint::from_limbs(&[u64::MAX - 2, 9]),
        ] {
            let mut x = p;
            x.add_small(3).unwrap();
            x.shr(2);
            for m in (3..=1_003).step_by(4) {
                assert_eq!(p.rem_u64(m) * ((m + 1) / 4) % m, x.rem_u64(m));
                let mut direct = p;
                direct.add_small(m as u128).unwrap();
                direct.shr(2);
                assert_eq!(x, direct);
                x.add_small(1).unwrap();
            }
        }
    }

    #[test]
    fn stack_divisor_search_matches_enumeration() {
        let factors = [(2, 3), (3, 2), (7, 1)];
        for m in (3..=99).step_by(4) {
            let (mut pairs, mut next, mut powers) = (Vec::new(), Vec::new(), Vec::new());
            enumerate_divisor_residues(m, &factors, &mut pairs, &mut next, &mut powers);
            let mut factor_powers = [0u64; 32];
            let mut offsets = [0usize; 4];
            for (i, &(prime, exponent)) in factors.iter().enumerate() {
                let start = offsets[i];
                factor_powers[start] = 1;
                for power in 1..=2 * exponent as usize {
                    factor_powers[start + power] = factor_powers[start + power - 1] * prime % m;
                }
                offsets[i + 1] = start + 2 * exponent as usize + 1;
            }
            for p in 0..m {
                let pp = [1, p, p * p % m];
                for q in 0..m {
                    let expected = pairs.iter().any(|&(d, quotient)| {
                        (0..=2).any(|power| {
                            (q + d * pp[power] % m).is_multiple_of(m)
                                && (q + quotient * pp[2 - power] % m).is_multiple_of(m)
                        })
                    });
                    assert_eq!(
                        divisor_residue_search(
                            m,
                            &factors,
                            &factor_powers,
                            &offsets,
                            0,
                            1,
                            1,
                            q,
                            &pp
                        ),
                        expected
                    );
                }
            }
        }
    }

    #[test]
    fn full_width_modular_arithmetic_and_primality_edges() {
        let modulus = EsBigUint::from_limbs(&[u64::MAX; ES_LIMBS]);
        let mut a = modulus;
        a.sub_assign(&EsBigUint::from_u64(1));
        let mut expected = modulus;
        expected.sub_assign(&EsBigUint::from_u64(2));
        assert_eq!(a.add_mod(&a, &modulus), Ok(expected));
        assert_eq!(
            EsBigUint::mul_mod(&a, &a, &modulus),
            Ok(EsBigUint::from_u64(1))
        );
        assert_eq!(is_probable_prime(&EsBigUint::from_u64(0)), Ok(false));
        assert_eq!(is_probable_prime(&EsBigUint::from_u64(1)), Ok(false));
        assert_eq!(is_probable_prime(&EsBigUint::from_u64(257)), Ok(true));
    }

    #[test]
    fn batch_error_rolls_back_partial_progress() {
        let mut current = BigUint::from_u128(1);
        let mut engine = ErdosStraussEngine::new(&current);
        engine.number = EsBigUint::from_limbs(&[u64::MAX; ES_LIMBS]);
        engine.number.sub_assign(&EsBigUint::from_u64(1));
        engine.number.copy_to_shared(&mut current);
        engine.residue = (engine.next_residue + MODULUS - 1) % MODULUS;
        let before = current;
        let residue = engine.residue;
        let index = engine.index;
        let remainders = engine.base_remainders.clone();
        let mut cal = [7; CALENDAR_DIGITS];
        let mut iter = 42;
        assert_eq!(
            engine.process_batch(&mut cal, &mut iter, &mut current),
            Err(ArithmeticError::Overflow)
        );
        assert_eq!(current, before);
        assert_eq!(engine.number, EsBigUint::from_shared(&before).unwrap());
        assert_eq!(engine.residue, residue);
        assert_eq!(engine.index, index);
        assert_eq!(engine.base_remainders, remainders);
        assert_eq!(cal, [7; CALENDAR_DIGITS]);
        assert_eq!(iter, 42);
    }

    #[test]
    fn register_batch_matches_general_path() {
        for start in [
            1u64,
            6_418_668_908_089,
            MODULUS - 1_000,
            u64::MAX - 20_000_000_000,
        ] {
            let mut current = BigUint::from_u128(start as u128);
            let mut reference_current = current;
            let mut fast = ErdosStraussEngine::new(&current);
            let mut reference = ErdosStraussEngine::new(&current);
            let mut calendar = [0; CALENDAR_DIGITS];
            let mut reference_calendar = calendar;
            let mut iter = 17;
            let mut reference_iter = iter;
            let actual = fast.process_batch(&mut calendar, &mut iter, &mut current);
            let expected = reference.process_batch_general(
                &mut reference_calendar,
                &mut reference_iter,
                &mut reference_current,
            );
            assert_eq!(actual, expected, "start={start}");
            assert_eq!(current, reference_current);
            assert_eq!(
                (fast.index, fast.next_residue, fast.residue, fast.number),
                (
                    reference.index,
                    reference.next_residue,
                    reference.residue,
                    reference.number
                )
            );
            assert_eq!(iter, reference_iter);
            assert_eq!(calendar, reference_calendar);
        }
    }

    #[test]
    fn windowed_batch_matches_reference_near_calendar_tick() {
        for start in [
            MODULUS as u128 - 500,
            u64::MAX as u128 - 500,
            u64::MAX as u128 + 500,
            (1u128 << 100) + 123,
        ] {
            let mut current = BigUint::from_u128(start);
            let mut reference_current = current;
            let mut engine = ErdosStraussEngine::new(&current);
            let mut reference = ErdosStraussEngine::new(&current);
            let mut cal = [3; CALENDAR_DIGITS];
            let mut reference_cal = cal;
            let mut iter = u128::MAX - 1_000;
            let mut reference_iter = iter;
            let actual = engine.process_batch(&mut cal, &mut iter, &mut current);
            let expected = reference.process_batch_general(
                &mut reference_cal,
                &mut reference_iter,
                &mut reference_current,
            );
            assert_eq!(actual, expected, "start={start}");
            assert_eq!(
                (current, cal, iter),
                (reference_current, reference_cal, reference_iter)
            );
            assert_eq!(
                (
                    engine.index,
                    engine.next_residue,
                    engine.residue,
                    engine.number
                ),
                (
                    reference.index,
                    reference.next_residue,
                    reference.residue,
                    reference.number
                )
            );
        }
    }

    #[test]
    fn delta_table_matches_stepwise_candidates() {
        assert_eq!(
            generate_test_segment(0, 840),
            vec![120, 48, 120, 72, 168, 312]
        );
        let test_len = 100_000u64;
        let mut generated = Vec::new();
        let mut keep = Vec::new();
        generate_segment_into(0, test_len, &mut generated, &mut keep);
        let direct: Vec<u64> = (0..test_len)
            .filter(|r| BASE_RESIDUES.contains(&(*r as usize % 840)))
            .filter(|r| SEGMENT_PRIMES.iter().all(|p| r % p != 0))
            .filter(|r| !mordell_filter(*r, MORDELL_PAIRS.get_or_init(mordell_pairs)))
            .collect();
        let mut reconstructed = Vec::with_capacity(generated.len());
        let mut r = first_segment_candidate(0);
        reconstructed.push(r);
        for delta in generated.iter().take(generated.len() - 1) {
            r += *delta as u64;
            reconstructed.push(r);
        }
        reconstructed.retain(|r| *r < test_len);
        assert_eq!(reconstructed, direct);
    }

    #[test]
    fn segment_generation_matches_direct_at_boundaries() {
        let pairs = MORDELL_PAIRS.get_or_init(mordell_pairs);
        let mut deltas = Vec::new();
        let mut keep = Vec::new();
        for (start, len) in [
            (1, 10),
            (839, 100_001),
            (SEG_LEN - 123, 90_321),
            (MODULUS - 100_003, 100_003),
        ] {
            generate_segment_into(start, len, &mut deltas, &mut keep);
            let direct: Vec<_> = (start..start + len)
                .filter(|r| BASE_RESIDUES.contains(&(*r as usize % 840)))
                .filter(|r| SEGMENT_PRIMES.iter().all(|p| r % p != 0))
                .filter(|r| !mordell_filter(*r, pairs))
                .collect();
            assert_eq!(deltas.len(), direct.len(), "start={start}");
            if let Some(&first) = direct.first() {
                let mut candidate = first;
                for (&delta, &expected) in deltas.iter().zip(&direct) {
                    assert_eq!(candidate, expected, "start={start}");
                    candidate += delta as u64;
                }
                let next = if start + len == MODULUS {
                    MODULUS + first_segment_candidate(0)
                } else {
                    first_segment_candidate(start + len)
                };
                assert_eq!(candidate, next, "start={start}");
            }
        }
    }

    #[test]
    fn reduced_filter_is_periodic() {
        assert!(MODULUS.is_multiple_of(840));
        assert_eq!(MODULUS, 802_241_960_520 * 37);
        assert!(SEGMENT_PRIMES.iter().all(|p| MODULUS.is_multiple_of(*p)));
        assert_eq!(sieve_primes()[0], 41);
        assert!(
            mordell_pairs()
                .iter()
                .all(|&(b, _)| MODULUS.is_multiple_of(b))
        );
        let pairs = mordell_pairs();
        for r in 0..50_000 {
            assert_eq!(
                mordell_filter(r, &pairs),
                mordell_filter(r + MODULUS, &pairs)
            );
        }
    }

    #[test]
    fn batch_factor_filter_matches_trial_division() {
        let primes = [
            37u64, 41, 43, 47, 53, 59, 61, 67, 71, 73, 79, 83, 89, 97, 101, 103, 107, 109, 113, 127,
        ];
        for n in 0..100_000 {
            let expected = n > 127 && primes.iter().any(|&p| n % p == 0);
            assert_eq!(has_batch_factor(&EsBigUint::from_u64(n)), expected, "n={n}");
        }
        for n in [
            EsBigUint::from_limbs(&[0, 1]),
            EsBigUint::from_limbs(&[u64::MAX, u64::MAX, 1]),
        ] {
            assert_eq!(
                has_batch_factor(&n),
                primes.iter().any(|&p| n.rem_u64(p) == 0)
            );
        }
    }

    #[test]
    fn cursor_matches_direct_candidates_at_boundaries_and_resume() {
        let pairs = MORDELL_PAIRS.get_or_init(mordell_pairs);
        let allowed = |r: u64| {
            BASE_RESIDUES.contains(&(r as usize % 840))
                && SEGMENT_PRIMES.iter().all(|p| !r.is_multiple_of(*p))
                && !mordell_filter(r, pairs)
        };
        for start in [0, SEG_LEN - 1000, SEG_LEN, MODULUS - 1000, MODULUS] {
            let current = BigUint::from_u128(start as u128);
            let engine = ErdosStraussEngine::new(&current);
            let expected = (start..).find(|n| allowed(n % MODULUS)).unwrap();
            let actual = engine.next_residue;
            assert_eq!(actual, expected % MODULUS, "start={start}");
            if engine.index < engine.table.len() {
                let next = (expected + 1..).find(|n| allowed(n % MODULUS)).unwrap();
                assert_eq!(
                    (actual + engine.table.delta(engine.index) as u64) % MODULUS,
                    next % MODULUS
                );
            }
        }
        let mut engine = ErdosStraussEngine::new(&BigUint::from_u128(1));
        let mut current = BigUint::from_u128(1);
        let mut cal = [0; CALENDAR_DIGITS];
        let mut iter = u128::MAX - 1;
        engine
            .process_batch(&mut cal, &mut iter, &mut current)
            .unwrap();
        let resumed = ErdosStraussEngine::new(&current);
        assert_eq!(
            engine.next_residue % MODULUS,
            resumed.next_residue % MODULUS
        );
        assert_eq!(engine.index, resumed.index);
        let mut resumed = resumed;
        let mut resumed_cal = cal;
        let mut resumed_iter = iter;
        let mut resumed_current = current;
        let a = engine
            .process_batch(&mut cal, &mut iter, &mut current)
            .unwrap();
        let b = resumed
            .process_batch(&mut resumed_cal, &mut resumed_iter, &mut resumed_current)
            .unwrap();
        assert_eq!(a, b);
        assert_eq!(current, resumed_current);
        assert_eq!(iter, resumed_iter);
        assert_eq!(cal, resumed_cal);
    }

    #[test]
    fn cursor_locates_each_candidate_and_next_gap() {
        let mut deltas = Vec::new();
        let mut keep = Vec::new();
        generate_segment_into(0, 100_000, &mut deltas, &mut keep);
        let first = first_segment_candidate(0);
        let mut candidate = first;
        for (index, &delta) in deltas.iter().enumerate() {
            assert_eq!(
                locate_candidate(candidate, first, &deltas),
                (index, candidate)
            );
            if index > 0 {
                assert_eq!(
                    locate_candidate(candidate - 1, first, &deltas),
                    (index, candidate)
                );
            }
            candidate += delta as u64;
        }
        assert_eq!(
            locate_candidate(candidate - 1, first, &deltas),
            (deltas.len(), candidate)
        );
    }

    #[test]
    fn cursor_saved_start_processes_without_index_overrun() {
        let mut current = BigUint::from_u128(6_418_668_908_089);
        let mut engine = ErdosStraussEngine::new(&current);
        let mut cal = [0; CALENDAR_DIGITS];
        let mut iter = 0;
        for _ in 0..3 {
            assert!(
                engine
                    .process_batch(&mut cal, &mut iter, &mut current)
                    .unwrap()
                    .is_some()
            );
        }
    }

    #[test]
    fn mordell_pair_reduction_preserves_filter() {
        let mut full = mordell_pairs_unreduced();
        full.extend(
            salle_mordell_certificates()
                .iter()
                .map(|&(b, r, _, _, _)| (b, r)),
        );
        let reduced = mordell_pairs();
        assert!(reduced.len() < full.len());
        for r in 0..50_000 {
            let before = full.iter().any(|&(b, forbidden)| r % b == forbidden);
            let after = mordell_filter(r, &reduced);
            assert_eq!(before, after, "residue {r}");
        }
    }

    #[test]
    fn salle_certificates_produce_exact_identities() {
        let certificates = salle_mordell_certificates();
        assert!(!certificates.is_empty());
        for &(b, r, m, d0, a) in certificates {
            assert!(MODULUS.is_multiple_of(b));
            let rad = b / (4 * m);
            assert!((rad * rad).is_multiple_of(d0));
            let first = m + 1 + (r + b - (m + 1) % b) % b;
            for n in (first..=m + 1 + 5 * b).step_by(b as usize) {
                let n = n as u128;
                let m = m as u128;
                let d0 = d0 as u128;
                assert!((n + m).is_multiple_of(4 * rad as u128));
                let x = (n + m) / 4;
                assert!((x * x).is_multiple_of(d0));
                let d = d0 * n.pow(a);
                let q = n * x;
                assert!((q * q).is_multiple_of(d));
                assert!((q + d).is_multiple_of(m));
                assert!((q + q * q / d).is_multiple_of(m));
                let y = (q + d) / m;
                let z = (q + q * q / d) / m;
                assert!(x > 0 && y > 0 && z > 0);
                // Cross-cancel before multiplying to keep the exact identity in u128.
                assert_eq!(m * x, m * (n + m) / 4);
                assert_eq!((q + d) * m, y * m * m);
                assert_eq!((q + q * q / d) * m, z * m * m);
                assert_eq!(d * (q * q / d), q * q);
            }
        }
        assert_eq!(decompose_u64(1_352_521), Ok(true));
    }

    #[test]
    fn constructs_small_prime_decompositions() {
        for p in
            (2..100_000).filter(|n| is_prime_u64(*n) && (*n == 2 || *n % 4 == 1 || *n % 4 == 3))
        {
            assert!(decompose_u64(p).unwrap(), "failed at {p}");
        }
    }

    #[test]
    fn batch_advances_and_ticks_calendar() {
        let mut engine = ErdosStraussEngine::new(&BigUint::from_u128(1));
        let mut cal = [0; CALENDAR_DIGITS];
        let mut iter = 0;
        let mut current = BigUint::from_u128(1);
        let result = engine
            .process_batch(&mut cal, &mut iter, &mut current)
            .unwrap();
        assert!(result.unwrap().0 > 0);
        assert!(current.limbs[0] > 1);
    }

    #[test]
    fn three_mod_four_identity_is_exact() {
        for n in (3u128..10_000).step_by(4) {
            let k = (n - 3) / 4;
            let x = k + 1;
            let y = x * n + 1;
            let z = x * n * y;
            assert_eq!(4 * x * y * z, n * (y * z + x * z + x * y));
        }
    }

    #[test]
    fn decomposes_1352521_and_large_primes() {
        assert_eq!(decompose_u64(1_352_521), Ok(true));
        assert_eq!(decompose_u64(4_067_401), Ok(true));
        assert_eq!(decompose_u64(1_000_000_000_039), Ok(true));
    }

    #[test]
    fn add_mod_preserves_carry_at_u64_boundary() {
        let lhs = EsBigUint::from_u64(u64::MAX);
        let rhs = EsBigUint::from_u64(1);
        let modulus = EsBigUint::from_limbs(&[u64::MAX, 1]);
        let result = lhs.add_mod(&rhs, &modulus).unwrap();
        assert_eq!(result.len, 2);
        assert_eq!(result.limbs[0], 0);
        assert_eq!(result.limbs[1], 1);
    }

    #[test]
    fn large_u64_prime_search_limit_is_not_a_counterexample() {
        assert_eq!(decompose_u64(312_379_146_577), Ok(true));
    }

    #[test]
    fn decomposes_multilimb_numbers_congruent_to_three_mod_four() {
        for len in [2, 4, 8] {
            let mut limbs = vec![0; len];
            limbs[0] = 3;
            limbs[len - 1] = 1;
            let value = EsBigUint::from_limbs(&limbs);
            let mut a = Vec::new();
            let mut b = Vec::new();
            let mut powers = Vec::new();
            let mut factors = Vec::new();
            let mut divisors = Vec::new();
            assert_eq!(
                decompose_big(
                    &value,
                    &mut a,
                    &mut b,
                    &mut powers,
                    &mut factors,
                    &mut divisors
                ),
                Ok(true),
                "limbs={len}"
            );
        }
    }

    #[test]
    fn decomposes_multilimb_number_congruent_to_one_mod_four() {
        let value = EsBigUint::from_limbs(&[1, 1]);
        let mut a = Vec::new();
        let mut b = Vec::new();
        let mut powers = Vec::new();
        let mut factors = Vec::new();
        let mut divisors = Vec::new();
        assert_eq!(
            decompose_big(
                &value,
                &mut a,
                &mut b,
                &mut powers,
                &mut factors,
                &mut divisors
            ),
            Ok(true)
        );
    }

    #[test]
    fn decomposes_composite_multilimb_after_m_31() {
        let value = EsBigUint::from_u128(44_266_825_929_526_187_689);
        assert_eq!(
            44_266_825_929_526_187_689u128,
            3_893_357u128 * 11_369_834_805_677
        );
        let (mut pairs, mut next, mut powers, mut factors, mut divisors) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for m in (3u64..=35).step_by(4) {
            let mut x = value;
            x.add_small(m as u128).unwrap();
            x.shr(2);
            let pm = value.rem_u64(m);
            let q = pm * x.rem_u64(m) % m;
            let residual = factor_big_small(x, &mut factors);
            if residual != EsBigUint::from_u64(1) {
                factors.push((residual.rem_u64(m), 1));
            }
            enumerate_divisor_residues(m, &factors, &mut pairs, &mut next, &mut powers);
            let pp = [1, pm, pm * pm % m];
            let found = pairs.iter().any(|&(d, quotient)| {
                (0..=2).any(|power| {
                    (q + d * pp[power] % m).is_multiple_of(m)
                        && (q + quotient * pp[2 - power] % m).is_multiple_of(m)
                })
            });
            assert_eq!(found, m == 35, "m={m}");
        }
        assert_eq!(
            decompose_big(
                &value,
                &mut pairs,
                &mut next,
                &mut powers,
                &mut factors,
                &mut divisors
            ),
            Ok(true)
        );
    }

    #[test]
    fn factors_composite_residual_with_pollard_rho() {
        let mut factors = Vec::new();
        let residual = factor_big_small(EsBigUint::from_u64(1_000_003 * 1_000_033), &mut factors);
        assert_eq!(residual, EsBigUint::from_u64(1));
        assert_eq!(factors, vec![(1_000_003, 1), (1_000_033, 1)]);
    }

    #[test]
    fn u64_factorization_matches_trial_division() {
        for n in 2u64..50_000 {
            let (factors, count) = factor_u64_small(n);
            let mut product = 1u64;
            for &(prime, exponent) in &factors[..count] {
                assert!(is_prime_u64(prime), "{n}: {prime}");
                product *= prime.pow(exponent);
            }
            assert_eq!(product, n);
        }
        let value = 1_000_003u64 * 1_000_033;
        let (factors, count) = factor_u64_small(value);
        assert_eq!(&factors[..count], &[(1_000_003, 1), (1_000_033, 1)]);
        let (factors, count) = factor_u64_small(1u64 << 63);
        assert_eq!(&factors[..count], &[(2, 63)]);
    }

    #[test]
    fn primality_matches_u128_reference() {
        fn reference(n: u64) -> bool {
            if n < 2 {
                return false;
            }
            if n.is_multiple_of(2) {
                return n == 2;
            }
            let s = (n - 1).trailing_zeros();
            let d = (n - 1) >> s;
            for a in [2u64, 325, 9375, 28178, 450775, 9780504, 1795265022] {
                let mut base = a % n;
                if base == 0 {
                    continue;
                }
                let mut x = 1u64;
                let mut exponent = d;
                while exponent != 0 {
                    if exponent & 1 != 0 {
                        x = (x as u128 * base as u128 % n as u128) as u64;
                    }
                    base = (base as u128 * base as u128 % n as u128) as u64;
                    exponent >>= 1;
                }
                if x == 1 || x == n - 1 {
                    continue;
                }
                let mut passed = false;
                for _ in 1..s {
                    x = (x as u128 * x as u128 % n as u128) as u64;
                    if x == n - 1 {
                        passed = true;
                        break;
                    }
                }
                if !passed {
                    return false;
                }
            }
            true
        }

        for (n, expected) in [
            (0, false),
            (1, false),
            (2, true),
            (3, true),
            (341, false),
            (2_047, false),
            (1_373_653, false),
            (3_215_031_751, false),
            (341_550_071_728_321, false),
            (3_825_123_056_546_413_051, false),
            (18_446_744_073_709_551_557, true),
            (u64::MAX, false),
        ] {
            assert_eq!(reference(n), expected, "reference n={n}");
            assert_eq!(is_prime_u64(n), expected, "n={n}");
        }
        for n in (0..100_000).chain((u64::MAX - 10_000)..=u64::MAX) {
            assert_eq!(is_prime_u64(n), reference(n), "n={n}");
        }
        for boundary in [2_152_302_898_747u64, 341_550_071_728_321] {
            for n in boundary - 1_000..=boundary + 1_000 {
                assert_eq!(is_prime_u64(n), reference(n), "n={n}");
            }
        }
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        for _ in 0..50_000 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            assert_eq!(is_prime_u64(state), reference(state), "n={state}");
        }
    }

    #[test]
    fn modular_multiplication_matches_u128_reference() {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        for modulus in [1, 2, 3, 1 << 32, (1 << 63) + 1, u64::MAX - 58, u64::MAX] {
            for value in [0, 1, modulus / 2, modulus - 1] {
                for other in [0, 1, modulus / 2, modulus - 1] {
                    let a = value % modulus;
                    let b = other % modulus;
                    assert_eq!(
                        mod_mul(a, b, modulus),
                        ((a as u128 * b as u128) % modulus as u128) as u64
                    );
                }
            }
            for _ in 0..10_000 {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                let a = state % modulus;
                state = state.wrapping_mul(0xda94_2042_e4dd_58b5).wrapping_add(1);
                let b = state % modulus;
                assert_eq!(
                    mod_mul(a, b, modulus),
                    ((a as u128 * b as u128) % modulus as u128) as u64
                );
            }
        }
    }

    #[test]
    fn small_prime_inverse_divisibility_matches_remainder() {
        let _ = decompose_u64_with_limit(5, 3, 3, &mut Vec::new());
        let primes = PRIMES_UNDER_2001.get().unwrap();
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        for &(prime, inverse, limit) in primes {
            assert_eq!(prime.wrapping_mul(inverse), 1);
            let largest_multiple = u64::MAX / prime * prime;
            for value in [
                0,
                1,
                prime - 1,
                prime,
                prime + 1,
                largest_multiple - 1,
                largest_multiple,
                u64::MAX,
            ] {
                assert_eq!(
                    value.wrapping_mul(inverse) <= limit,
                    value % prime == 0,
                    "value={value}, prime={prime}"
                );
            }
            for _ in 0..1_000 {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                assert_eq!(
                    state.wrapping_mul(inverse) <= limit,
                    state.is_multiple_of(prime),
                    "value={state}, prime={prime}"
                );
                let multiple = (state % (limit + 1)) * prime;
                assert!(multiple.wrapping_mul(inverse) <= limit);
            }
        }
        for value in [0, 1, 2, 3, u64::MAX - 1, u64::MAX] {
            assert_eq!(value & 1 == 0, value % 2 == 0);
        }
    }

    #[test]
    fn divisor_stack_overflow_uses_reusable_fallback() {
        let p = 36_941u64;
        let x = (p + 19) / 4;
        let (factors, count) = factor_u64_small(x);
        let divisor_count: usize = factors[..count]
            .iter()
            .map(|&(_, exponent)| 2 * exponent as usize + 1)
            .product();
        assert_eq!(divisor_count, 567);
        assert!(divisor_count > DIVISOR_STACK_CAPACITY);
        let mut divisors = Vec::new();
        let run = |divisors: &mut Vec<u128>| {
            decompose_u64_divisor_fallback(
                p,
                19,
                x,
                x as u128 * x as u128,
                p as u128 * x as u128,
                &factors[..count],
                divisors,
            )
        };
        assert_eq!(run(&mut divisors), Ok(true));
        assert_eq!(divisors.len(), divisor_count);
        let capacity = divisors.capacity();
        assert_eq!(run(&mut divisors), Ok(true));
        assert_eq!(divisors.capacity(), capacity);
    }

    #[test]
    fn partial_divisor_search_matches_full_enumeration() {
        let mut fast_buffer = Vec::new();
        let mut reference_buffer = Vec::new();
        for p in (5u64..2_000).step_by(4) {
            for m in (3u64..=31).step_by(4) {
                let x = (p + m) / 4;
                let q = p as u128 * x as u128;
                let x_sq = x as u128 * x as u128;
                let (factors, count) = factor_u64_small(x);
                let expected = decompose_u64_divisor_fallback(
                    p,
                    m,
                    x,
                    x_sq,
                    q,
                    &factors[..count],
                    &mut reference_buffer,
                )
                .unwrap();
                let actual = decompose_u64_with_limit(p, m, m, &mut fast_buffer);
                assert_eq!(
                    actual,
                    if expected {
                        Ok(true)
                    } else {
                        Err(ArithmeticError::SearchLimit)
                    },
                    "p={p}, m={m}"
                );
            }
        }
    }

    #[test]
    #[ignore]
    fn benchmark_saved_start() {
        let mut current = BigUint::from_u128(6_418_668_908_089);
        let load_start = std::time::Instant::now();
        let mut engine = ErdosStraussEngine::new(&current);
        eprintln!(
            "sieve initialization: {:?}; candidates: {}",
            load_start.elapsed(),
            engine.table.len()
        );
        let mut calendar = [0; CALENDAR_DIGITS];
        let mut iter = 0;
        engine
            .process_batch(&mut calendar, &mut iter, &mut current)
            .unwrap()
            .unwrap();
        let start = std::time::Instant::now();
        let mut processed = 0u128;
        while start.elapsed().as_secs_f64() < 2.0 {
            let (count, _) = engine
                .process_batch(&mut calendar, &mut iter, &mut current)
                .unwrap()
                .unwrap();
            processed += count;
        }
        eprintln!(
            "saved-start throughput: {:.0} numbers/s",
            processed as f64 / start.elapsed().as_secs_f64()
        );
    }

    #[test]
    #[ignore]
    fn benchmark_multilimb_throughput() {
        for (bits, exponent) in [(128, 100), (512, 500)] {
            let mut limbs = [0u64; ES_LIMBS];
            limbs[exponent / 64] = 1u64 << (exponent % 64);
            let start_number = EsBigUint::from_limbs(&limbs[..exponent / 64 + 1]);
            let mut current = BigUint::from_u128(0);
            start_number.copy_to_shared(&mut current);
            let mut engine = ErdosStraussEngine::new(&current);
            let mut calendar = [0; CALENDAR_DIGITS];
            let mut iter = 0;
            engine
                .process_batch(&mut calendar, &mut iter, &mut current)
                .unwrap()
                .unwrap();
            let start = std::time::Instant::now();
            let mut processed = 0u128;
            while start.elapsed().as_secs_f64() < 2.0 {
                let (count, _) = engine
                    .process_batch(&mut calendar, &mut iter, &mut current)
                    .unwrap()
                    .unwrap();
                processed += count;
            }
            eprintln!(
                "{bits}-bit (2^{exponent}) throughput: {:.0} numbers/s ({processed} numbers)",
                processed as f64 / start.elapsed().as_secs_f64()
            );
        }
    }

    #[test]
    #[ignore]
    fn benchmark_segment_generation() {
        let mut deltas = Vec::new();
        let mut keep = Vec::new();
        let initialization = std::time::Instant::now();
        generate_segment_into(0, SEG_LEN, &mut deltas, &mut keep);
        eprintln!("segment initialization: {:?}", initialization.elapsed());
        let start = std::time::Instant::now();
        let mut candidates = 0usize;
        for i in 0..1000 {
            generate_segment_into(i * SEG_LEN, SEG_LEN, &mut deltas, &mut keep);
            candidates += deltas.len();
        }
        eprintln!(
            "segment generation: {:.0} numbers/s, {candidates} candidates in 1000 segments",
            1000.0 * SEG_LEN as f64 / start.elapsed().as_secs_f64(),
        );
    }

    #[test]
    #[ignore]
    fn benchmark_candidate_stages() {
        let start_number = 6_418_668_908_089u64;
        let mut engine = ErdosStraussEngine::new(&BigUint::from_u128(start_number as u128));
        let first_distance = (engine.next_residue + MODULUS - engine.residue) % MODULUS;
        let mut candidate = start_number + first_distance;
        let mut samples = Vec::with_capacity(300_000);
        let mut wraps = 0;
        while samples.len() < samples.capacity() {
            samples.push(candidate);
            candidate += engine.table.delta(engine.index) as u64;
            engine.index += 1;
            if engine.index == engine.table.len() {
                engine.index = 0;
                wraps += 1;
            }
        }
        let start = std::time::Instant::now();
        let primes: Vec<_> = samples
            .iter()
            .copied()
            .filter(|&n| is_prime_u64(n))
            .collect();
        let primality_time = start.elapsed();
        let start = std::time::Instant::now();
        let mut divisors = Vec::new();
        for &p in &primes {
            assert!(decompose_u64_deep(p, &mut divisors).unwrap());
        }
        eprintln!(
            "candidates {}, span {}, period wraps {}, primes {}; primality {:?}, decomposition {:?}",
            samples.len(),
            candidate - start_number,
            wraps,
            primes.len(),
            primality_time,
            start.elapsed()
        );
    }
    fn generate_test_segment(start: u64, modulus: u64) -> Vec<u32> {
        let residues: Vec<u64> = (0..modulus)
            .filter(|r| BASE_RESIDUES.contains(&(*r as usize)))
            .collect();
        let mut deltas = Vec::with_capacity(residues.len());
        for i in 0..residues.len() {
            let next = if i + 1 == residues.len() {
                start + modulus + BASE_RESIDUES[0] as u64
            } else {
                residues[i + 1]
            };
            deltas.push((next - residues[i]) as u32);
        }
        deltas
    }

    fn mordell_pairs_unreduced() -> Vec<(u64, u64)> {
        let mut divisors = vec![1u64];
        for p in SMALL_PRIMES {
            let old_len = divisors.len();
            for i in 0..old_len {
                divisors.push(divisors[i] * p);
            }
        }
        let mut pairs = Vec::new();
        for &m in &divisors {
            if m > 1 && m % 4 == 3 {
                for &b in &divisors {
                    if b > 1 && b % m == m - 1 {
                        pairs.push((b, (b - m % b) % b));
                    }
                }
            }
        }
        pairs.sort_unstable();
        pairs.dedup();
        pairs
    }
}
