// SPDX-License-Identifier: AGPL-3.0-only

use crate::engine_common::{ArithmeticError, BigUint, BigUintN, CALENDAR_DIGITS, MAX_NUMBER_LIMBS};
use std::sync::OnceLock;

const MODULUS: u64 = 802_241_960_520;
const SEG_LEN: u64 = 4_084_080;
const BASE_RESIDUES: [usize; 6] = [1, 121, 169, 289, 361, 529];
const SMALL_PRIMES: [u64; 10] = [3, 5, 7, 11, 13, 17, 19, 23, 29, 31];
const SEGMENT_PRIMES: &[u64] = &[11, 13, 17, 19, 23, 29, 31];
const PRIMES_UNDER_256: [u64; 54] = [
    2, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37, 41, 43, 47, 53, 59, 61, 67, 71, 73, 79, 83, 89, 97,
    101, 103, 107, 109, 113, 127, 131, 137, 139, 149, 151, 157, 163, 167, 173, 179, 181, 191, 193,
    197, 199, 211, 223, 227, 229, 233, 239, 241, 251,
];
const STREAM_SMALL_PRIME_PRODUCT: u64 = 304_250_263_527_210; // 41#
const FAST_DECOMPOSITION_M_LIMIT: u64 = 127;
const DIVISOR_STACK_CAPACITY: usize = 512;
const ES_LIMBS: usize = 16;
const ES_BATCH_CANDIDATES: usize = 64;
static MORDELL_PAIRS: OnceLock<Vec<(u64, u64)>> = OnceLock::new();

type EsBigUint = BigUintN<ES_LIMBS>;

impl EsBigUint {
    fn from_u64(value: u64) -> Self {
        Self::from_limbs(&[value])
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

pub(super) struct ErdosStraussEngine {
    deltas: Vec<u32>,
    keep_buf: Vec<bool>,
    divisor_residues: Vec<(u64, u64)>,
    next_divisor_residues: Vec<(u64, u64)>,
    p_powers: Vec<u64>,
    factors: Vec<(u64, u32)>,
    divisors: Vec<u128>,
    index: usize,
    segment_start: u64,
    next_residue: u64,
    number: EsBigUint,
    residue: u64,
}

impl ErdosStraussEngine {
    pub(super) fn new(current: &BigUint) -> Self {
        let number =
            EsBigUint::from_shared(current).expect("Erdos-Strauss state exceeds 1024 bits");
        let residue = number.rem_u64(MODULUS);
        let segment_start = residue / SEG_LEN * SEG_LEN;
        let mut deltas = Vec::with_capacity(2_500);
        let mut keep_buf = vec![true; SEG_LEN.div_ceil(840) as usize];
        generate_segment_into(
            segment_start,
            SEG_LEN.min(MODULUS - segment_start),
            &mut deltas,
            &mut keep_buf,
        );
        let first = first_segment_candidate(segment_start);
        let (index, next_residue) = locate_candidate(residue, first, &deltas);
        Self {
            deltas,
            keep_buf,
            divisor_residues: Vec::with_capacity(DIVISOR_STACK_CAPACITY),
            next_divisor_residues: Vec::with_capacity(DIVISOR_STACK_CAPACITY),
            p_powers: Vec::with_capacity(65),
            factors: Vec::with_capacity(64),
            divisors: Vec::new(),
            index,
            segment_start,
            next_residue,
            number,
            residue,
        }
    }

    pub(super) fn process_batch(
        &mut self,
        cal: &mut [u128; CALENDAR_DIGITS],
        iter: &mut u128,
        current: &mut BigUint,
    ) -> Result<Option<(u128, bool)>, ArithmeticError> {
        let saved = (
            self.index,
            self.segment_start,
            self.next_residue,
            self.number,
            self.residue,
        );
        let saved_cal = *cal;
        let saved_iter = *iter;
        let result = self.process_batch_inner(cal, iter, current);
        if result.is_err() {
            if self.segment_start != saved.1 {
                generate_segment_into(
                    saved.1,
                    SEG_LEN.min(MODULUS - saved.1),
                    &mut self.deltas,
                    &mut self.keep_buf,
                );
            }
            (
                self.index,
                self.segment_start,
                self.next_residue,
                self.number,
                self.residue,
            ) = saved;
            *cal = saved_cal;
            *iter = saved_iter;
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
        let mut tick = false;
        'batch: for _ in 0..ES_BATCH_CANDIDATES {
            while self.index >= self.deltas.len() {
                if processed != 0 {
                    break 'batch;
                }
                self.segment_start += SEG_LEN.min(MODULUS - self.segment_start);
                if self.segment_start == MODULUS {
                    self.segment_start = 0;
                }
                generate_segment_into(
                    self.segment_start,
                    SEG_LEN.min(MODULUS - self.segment_start),
                    &mut self.deltas,
                    &mut self.keep_buf,
                );
                self.index = 0;
                self.next_residue = first_segment_candidate(self.segment_start);
            }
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
            if !has_stream_factor(&self.number) {
                let prime = if self.number.len == 1 {
                    is_prime_u64(self.number.limbs[0])
                } else {
                    is_probable_prime(&self.number)?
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
            }
            let delta = self.deltas[self.index] as u64;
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
fn has_stream_factor(n: &EsBigUint) -> bool {
    if n.len == 1 {
        let value = n.limbs[0];
        return gcd(value, STREAM_SMALL_PRIME_PRODUCT) > 1
            || gcd(value % 61_488_978_258_849_141, 61_488_978_258_849_141) > 1
            || gcd(value % 66_208_308_895_829, 66_208_308_895_829) > 1
            || gcd(value % 56_609_819, 56_609_819) > 1;
    }
    [3u64, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37, 41, 43, 47, 53]
        .iter()
        .any(|&prime| n.rem_u64(prime) == 0)
        || gcd(n.rem_u64(61_488_978_258_849_141), 61_488_978_258_849_141) > 1
        || gcd(n.rem_u64(66_208_308_895_829), 66_208_308_895_829) > 1
        || gcd(n.rem_u64(56_609_819), 56_609_819) > 1
}

#[inline(always)]
fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

fn generate_segment_into(
    segment_start: u64,
    segment_len: u64,
    deltas: &mut Vec<u32>,
    keep: &mut Vec<bool>,
) {
    let pairs = MORDELL_PAIRS.get_or_init(mordell_pairs);
    let end = segment_start + segment_len;
    deltas.clear();
    let count = segment_len.div_ceil(840) as usize;
    keep.resize(count, true);
    for base in BASE_RESIDUES {
        keep.fill(true);
        let first = segment_start + ((base as u64 + 840 - segment_start % 840) % 840);
        for &p in SEGMENT_PRIMES {
            mark_congruence(keep, first, 840, p, 0);
        }
        for &(b, forbidden) in pairs {
            mark_congruence(keep, first, 840, b, forbidden);
        }
        for (k, &allowed) in keep.iter().enumerate() {
            let r = first + k as u64 * 840;
            if allowed && r < end {
                deltas.push((r - segment_start) as u32);
            }
        }
    }
    deltas.sort_unstable();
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
        *last = (next_first - (segment_start + previous_offset)) as u32;
    }
}

fn mark_congruence(keep: &mut [bool], first: u64, step: u64, modulus: u64, target: u64) {
    let g = gcd(step, modulus);
    let rhs = (target + modulus - first % modulus) % modulus;
    if !rhs.is_multiple_of(g) {
        return;
    }
    let reduced_mod = modulus / g;
    let reduced_step = step / g;
    let reduced_rhs = rhs / g;
    let inverse = inverse_mod(reduced_step % reduced_mod, reduced_mod);
    let start = ((reduced_rhs as u128 * inverse as u128) % reduced_mod as u128) as usize;
    let stride = reduced_mod as usize;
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

#[inline(always)]
fn mordell_filter(r: u64, pairs: &[(u64, u64)]) -> bool {
    pairs.iter().any(|&(b, forbidden)| r % b == forbidden)
}

fn is_probable_prime(n: &EsBigUint) -> Result<bool, ArithmeticError> {
    if *n < EsBigUint::from_u64(2) {
        return Ok(false);
    }
    for &prime in &PRIMES_UNDER_256 {
        if n.len == 1 && n.limbs[0] == prime {
            return Ok(true);
        }
        if n.rem_u64(prime) == 0 {
            return Ok(false);
        }
    }
    let mut minus_one = *n;
    minus_one.sub_assign(&EsBigUint::from_u64(1));
    let mut d = minus_one;
    let mut s = 0;
    while d.limbs[0] & 1 == 0 {
        d.shr(1);
        s += 1;
    }
    for base in [
        2u64, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37, 41, 43, 47, 53,
    ] {
        let a = EsBigUint::from_u64(base);
        let mut x = EsBigUint::mod_pow(&a, &d, n)?;
        if x.cmp(&EsBigUint::from_u64(1)) == std::cmp::Ordering::Equal
            || x.cmp(&minus_one) == std::cmp::Ordering::Equal
        {
            continue;
        }
        let mut witness = true;
        for _ in 1..s {
            x = EsBigUint::mul_mod(&x, &x, n)?;
            if x.cmp(&minus_one) == std::cmp::Ordering::Equal {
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
    divisor_residues: &mut Vec<(u64, u64)>,
    next: &mut Vec<(u64, u64)>,
    p_powers: &mut Vec<u64>,
    factors: &mut Vec<(u64, u32)>,
    divisors: &mut Vec<u128>,
) -> Result<bool, ArithmeticError> {
    if p.len == 1 {
        return decompose_u64_deep(p.limbs[0], divisors);
    }
    if p.limbs[0] & 3 == 3 {
        return Ok(true);
    }

    for m in (3u64..=10_000_000).step_by(4) {
        let mut x = *p;
        x.add_small(m as u128)?;
        x.shr(2);

        let p_mod_m = p.rem_u64(m);
        let x_mod_m = x.rem_u64(m);
        let q_mod_m = p_mod_m * x_mod_m % m;
        let residual = factor_big_small(x, factors);
        if residual.cmp(&EsBigUint::from_u64(1)) != std::cmp::Ordering::Equal {
            // Keep the remaining cofactor as an opaque factor. Its exact
            // factorization is unnecessary for the three whole-cofactor cases.
            factors.push((residual.rem_u64(m), 1));
        }
        enumerate_divisor_residues(m, factors, divisor_residues, next, p_powers);
        for &(d0_mod_m, x_sq_div_d0_mod_m) in divisor_residues.iter() {
            for p_power in 0..=2u32 {
                let p_factor_mod_m = p_mod_m.pow(p_power) % m;
                let d_mod_m = d0_mod_m * p_factor_mod_m % m;
                if !(q_mod_m + d_mod_m).is_multiple_of(m) {
                    continue;
                }
                let quotient_mod_m = (p_mod_m.pow(2 - p_power) % m) * x_sq_div_d0_mod_m % m;
                if (q_mod_m + quotient_mod_m).is_multiple_of(m) {
                    return Ok(true);
                }
            }
        }
    }
    Err(ArithmeticError::SearchLimit)
}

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

fn is_prime_u64(n: u64) -> bool {
    if n < 2 {
        return false;
    }
    for p in PRIMES_UNDER_256 {
        if n == p {
            return true;
        }
        if n.is_multiple_of(p) {
            return false;
        }
    }
    let mut d = n - 1;
    let s = d.trailing_zeros();
    d >>= s;
    for a in [2u64, 325, 9375, 28178, 450775, 9780504, 1795265022] {
        if a % n == 0 {
            continue;
        }
        let mut x = mod_pow(a % n, d, n);
        if x == 1 || x == n - 1 {
            continue;
        }
        let mut witness = true;
        for _ in 1..s {
            x = ((x as u128 * x as u128) % n as u128) as u64;
            if x == n - 1 {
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

fn mod_pow(mut base: u64, mut exp: u64, modulus: u64) -> u64 {
    let mut result = 1u64;
    while exp > 0 {
        if exp & 1 != 0 {
            result = ((result as u128 * base as u128) % modulus as u128) as u64;
        }
        base = ((base as u128 * base as u128) % modulus as u128) as u64;
        exp >>= 1;
    }
    result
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
    for m in (m_start..=m_limit).step_by(4) {
        let x = ((p as u128 + m as u128) / 4) as u64;
        let q = p as u128 * x as u128;
        let x_sq = x as u128 * x as u128;
        let p_mod_m = p % m;
        let q_mod_m = p_mod_m * (x % m) % m;
        let p_factors = [1, p as u128, (p as u128) * (p as u128)];
        let p_mod_powers = [1, p_mod_m, p_mod_m.pow(2) % m];
        for power in 0..=2 {
            if p_factors[power] <= q
                && (q_mod_m + p_mod_powers[power]).is_multiple_of(m)
                && (q_mod_m + p_mod_powers[2 - power] * (x_sq % m as u128) as u64 % m)
                    .is_multiple_of(m)
            {
                return Ok(true);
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
        for &d0 in &divisors[..divisor_count] {
            for p_power in 0..=2 {
                let p_factor = p_factors[p_power];
                let Some(d) = d0.checked_mul(p_factor) else {
                    continue;
                };
                if d > q {
                    continue;
                }
                if !(q_mod_m + (d % m as u128) as u64).is_multiple_of(m) {
                    continue;
                }
                let x_sq_div_d0 = x_sq / d0;
                let q_sq_div_d_mod_m =
                    p_mod_powers[2 - p_power] * ((x_sq_div_d0 % m as u128) as u64) % m;
                if (q_mod_m + q_sq_div_d_mod_m).is_multiple_of(m) {
                    return Ok(true);
                }
            }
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
    let q_mod_m = (p % m) * (x % m) % m;
    for &d0 in divisors.iter() {
        let x_sq_div_d0 = x_sq / d0;
        for p_power in 0..=2u32 {
            let Some(p_factor) = (p as u128).checked_pow(p_power) else {
                continue;
            };
            let Some(d) = d0.checked_mul(p_factor) else {
                continue;
            };
            if d > q || !(q_mod_m + (d % m as u128) as u64).is_multiple_of(m) {
                continue;
            }
            let quotient_mod_m =
                ((p % m).pow(2 - p_power) % m) * ((x_sq_div_d0 % m as u128) as u64) % m;
            if (q_mod_m + quotient_mod_m).is_multiple_of(m) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn factor_u64_small(n: u64) -> ([(u64, u32); 16], usize) {
    let mut factors = [(0u64, 0u32); 16];
    let mut prime_factors = [0; 64];
    let mut prime_count = 0;
    factor_u64_rho(n, &mut prime_factors, &mut prime_count);
    prime_factors[..prime_count].sort_unstable();
    let mut len = 0;
    for &prime in &prime_factors[..prime_count] {
        if len > 0 && factors[len - 1].0 == prime {
            factors[len - 1].1 += 1;
        } else {
            factors[len] = (prime, 1);
            len += 1;
        }
    }
    (factors, len)
}

fn factor_big_small(n: EsBigUint, factors: &mut Vec<(u64, u32)>) -> EsBigUint {
    let mut residual = n;
    factors.clear();
    let mut p = 2u64;
    while p <= 1_000 {
        if residual.rem_u64(p) == 0 {
            let mut exponent = 0;
            while residual.rem_u64(p) == 0 {
                residual.div_small(p);
                exponent += 1;
            }
            factors.push((p, exponent));
        }
        p += if p == 2 { 1 } else { 2 };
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
    let mut c = 1u64;
    loop {
        let (mut x, mut y, mut divisor) = (2u64, 2u64, 1u64);
        while divisor == 1 {
            x = ((mod_mul(x, x, n) as u128 + c as u128) % n as u128) as u64;
            y = ((mod_mul(y, y, n) as u128 + c as u128) % n as u128) as u64;
            y = ((mod_mul(y, y, n) as u128 + c as u128) % n as u128) as u64;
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
    ((a as u128 * b as u128) % modulus as u128) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(cal, [7; CALENDAR_DIGITS]);
        assert_eq!(iter, 42);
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
            let actual = if engine.index == engine.deltas.len() {
                engine.next_residue % MODULUS
            } else {
                engine.next_residue
            };
            assert_eq!(actual, expected % MODULUS, "start={start}");
            if engine.index < engine.deltas.len() {
                let next = (expected + 1..).find(|n| allowed(n % MODULUS)).unwrap();
                assert_eq!(
                    (actual + engine.deltas[engine.index] as u64) % MODULUS,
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
        generate_segment_into(0, SEG_LEN, &mut deltas, &mut keep);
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
        let full = mordell_pairs_unreduced();
        let reduced = mordell_pairs();
        assert!(reduced.len() < full.len());
        for r in 0..50_000 {
            let before = full.iter().any(|&(b, forbidden)| r % b == forbidden);
            let after = mordell_filter(r, &reduced);
            assert_eq!(before, after, "residue {r}");
        }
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
    fn divisor_stack_overflow_uses_reusable_fallback() {
        let p = 1_361_357u64;
        let x = p.div_ceil(4);
        let (factors, count) = factor_u64_small(x);
        let divisor_count: usize = factors[..count]
            .iter()
            .map(|&(_, exponent)| 2 * exponent as usize + 1)
            .product();
        assert_eq!(divisor_count, 1_215);
        assert!(divisor_count > DIVISOR_STACK_CAPACITY);
        let mut divisors = Vec::new();
        assert_eq!(decompose_u64_with_limit(p, 3, 3, &mut divisors), Ok(true));
        assert_eq!(divisors.len(), divisor_count);
        let capacity = divisors.capacity();
        assert_eq!(decompose_u64_with_limit(p, 3, 3, &mut divisors), Ok(true));
        assert_eq!(divisors.capacity(), capacity);
    }

    #[test]
    #[ignore]
    fn benchmark_saved_start() {
        let mut current = BigUint::from_u128(6_418_668_908_089);
        let mut engine = ErdosStraussEngine::new(&current);
        let mut calendar = [0; CALENDAR_DIGITS];
        let mut iter = 0;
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
    fn benchmark_segment_generation() {
        let mut deltas = Vec::new();
        let mut keep = Vec::new();
        let start = std::time::Instant::now();
        for i in 0..1000 {
            generate_segment_into(i * SEG_LEN, SEG_LEN, &mut deltas, &mut keep);
        }
        eprintln!(
            "segment generation: {:.0} numbers/s",
            1000.0 * SEG_LEN as f64 / start.elapsed().as_secs_f64()
        );
    }

    #[test]
    #[ignore]
    fn benchmark_candidate_stages() {
        let start_number = 6_418_668_908_089u64;
        let mut engine = ErdosStraussEngine::new(&BigUint::from_u128(start_number as u128));
        let mut candidate = start_number
            + (engine.next_residue + MODULUS - engine.residue) % MODULUS;
        let mut samples = Vec::with_capacity(300_000);
        let mut segments = 0;
        while samples.len() < samples.capacity() {
            if engine.index == engine.deltas.len() {
                engine.segment_start += SEG_LEN.min(MODULUS - engine.segment_start);
                if engine.segment_start == MODULUS {
                    engine.segment_start = 0;
                }
                generate_segment_into(
                    engine.segment_start,
                    SEG_LEN.min(MODULUS - engine.segment_start),
                    &mut engine.deltas,
                    &mut engine.keep_buf,
                );
                engine.index = 0;
                segments += 1;
                continue;
            }
            samples.push(candidate);
            candidate += engine.deltas[engine.index] as u64;
            engine.index += 1;
        }
        let start = std::time::Instant::now();
        let survivors: Vec<_> = samples
            .iter()
            .copied()
            .filter(|&n| !has_stream_factor(&EsBigUint::from_u64(n)))
            .collect();
        let filter_time = start.elapsed();
        let start = std::time::Instant::now();
        let primes: Vec<_> = survivors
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
            "candidates {}, span {}, segment transitions {}, survivors {}, primes {}; filter {:?}, primality {:?}, decomposition {:?}",
            samples.len(),
            candidate - start_number,
            segments,
            survivors.len(),
            primes.len(),
            filter_time,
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
