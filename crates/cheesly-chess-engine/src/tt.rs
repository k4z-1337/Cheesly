use crate::types::{Move, MATE_THRESHOLD};
use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};

pub const TT_EXACT: u8 = 1;
pub const TT_LOWER: u8 = 2; // Beta cutoff (score >= beta)
pub const TT_UPPER: u8 = 3; // Fail low (score <= alpha)
pub const TT_NO_EVAL: i16 = i16::MIN;

const BUCKET_SLOTS: usize = 4;

#[derive(Copy, Clone, Debug)]
pub struct TtEntry {
    pub best_move: Move,
    pub score: i32,
    pub static_eval: i16,
    pub depth: u8,
    pub flag: u8,
    pub was_pv: bool,
}

/// 64-byte cache-line-aligned 4-way set-associative lock-free XOR bucket.
/// Each slot holds `(key_xor_data, data)` = 16 bytes; 4 slots = exact 64-byte x86 cache line!
#[repr(C, align(64))]
struct TtBucket {
    slots: [(AtomicU64, AtomicU64); BUCKET_SLOTS],
}

impl TtBucket {
    fn empty() -> Self {
        Self {
            slots: [
                (AtomicU64::new(0), AtomicU64::new(0)),
                (AtomicU64::new(0), AtomicU64::new(0)),
                (AtomicU64::new(0), AtomicU64::new(0)),
                (AtomicU64::new(0), AtomicU64::new(0)),
            ],
        }
    }
}

/// 4-way cache-line-aligned lock-free XOR-keyed Transposition Table for Lazy SMP.
/// Preserves deep PV nodes under hash pressure and fetches all 4 candidate slots in one cache line.
pub struct TranspositionTable {
    buckets: Vec<TtBucket>,
    mask: usize,
    generation: AtomicU8,
}

impl TranspositionTable {
    pub fn new_mb(mb: usize) -> Self {
        let bytes = mb.clamp(1, 4096) * 1024 * 1024;
        let bucket_bytes = std::mem::size_of::<TtBucket>(); // 64 bytes
        let raw_buckets = (bytes / bucket_bytes).max(256);
        let count = (raw_buckets.next_power_of_two() >> 1).max(256);
        let mut buckets = Vec::with_capacity(count);
        for _ in 0..count {
            buckets.push(TtBucket::empty());
        }
        Self {
            buckets,
            mask: count - 1,
            generation: AtomicU8::new(1),
        }
    }

    pub fn clear(&self) {
        for b in &self.buckets {
            for (k, d) in &b.slots {
                k.store(0, Ordering::Relaxed);
                d.store(0, Ordering::Relaxed);
            }
        }
        self.generation.store(1, Ordering::Relaxed);
    }

    pub fn new_search(&self) {
        // 5-bit generation wraps 1..=31 (never 0)
        let prev = self.generation.load(Ordering::Relaxed);
        let next = if prev >= 31 { 1 } else { prev + 1 };
        self.generation.store(next, Ordering::Relaxed);
    }

    #[inline(always)]
    fn pack(
        best_move: Move,
        score: i16,
        static_eval: i16,
        depth: u8,
        flag: u8,
        was_pv: bool,
        age: u8,
    ) -> u64 {
        let mv_bits = best_move.to_u16() as u64;
        let score_bits = (score as u16) as u64;
        let depth_bits = depth as u64;
        let pv_bit = if was_pv { 0x04u8 } else { 0u8 };
        let flag_pv_age = ((age & 0x1F) << 3) | pv_bit | (flag & 0x03);
        let eval_bits = (static_eval as u16) as u64;
        mv_bits
            | (score_bits << 16)
            | (depth_bits << 32)
            | ((flag_pv_age as u64) << 40)
            | (eval_bits << 48)
    }

    #[inline(always)]
    fn unpack(data: u64) -> (Move, i16, i16, u8, u8, bool, u8) {
        let mv = Move::from_u16((data & 0xFFFF) as u16);
        let score = ((data >> 16) & 0xFFFF) as u16 as i16;
        let depth = ((data >> 32) & 0xFF) as u8;
        let flag_pv_age = ((data >> 40) & 0xFF) as u8;
        let static_eval = ((data >> 48) & 0xFFFF) as u16 as i16;
        let flag = flag_pv_age & 0x03;
        let was_pv = (flag_pv_age & 0x04) != 0;
        let age = (flag_pv_age >> 3) & 0x1F;
        (mv, score, static_eval, depth, flag, was_pv, age)
    }

    #[inline(always)]
    pub fn prefetch(&self, hash: u64) {
        #[cfg(target_arch = "x86_64")]
        unsafe {
            let idx = (hash as usize) & self.mask;
            let ptr = self.buckets.as_ptr().add(idx) as *const i8;
            core::arch::x86_64::_mm_prefetch(ptr, core::arch::x86_64::_MM_HINT_T0);
        }
        #[cfg(not(target_arch = "x86_64"))]
        let _ = hash;
    }

    #[inline(always)]
    pub fn probe(&self, hash: u64, ply: usize) -> Option<TtEntry> {
        let idx = (hash as usize) & self.mask;
        let bucket = &self.buckets[idx];
        for (k_atom, d_atom) in &bucket.slots {
            let data = d_atom.load(Ordering::Relaxed);
            if data == 0 {
                continue;
            }
            let key_xor = k_atom.load(Ordering::Relaxed);
            if (key_xor ^ data) != hash {
                continue;
            }
            let (best_move, raw_score, static_eval, depth, flag, was_pv, _age) = Self::unpack(data);
            if flag == 0 {
                continue;
            }
            return Some(TtEntry {
                best_move,
                score: score_from_tt(raw_score as i32, ply),
                static_eval,
                depth,
                flag,
                was_pv,
            });
        }
        None
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub fn store(
        &self,
        hash: u64,
        best_move: Move,
        score: i32,
        static_eval: i16,
        depth: u8,
        flag: u8,
        was_pv: bool,
        ply: usize,
    ) {
        let idx = (hash as usize) & self.mask;
        let bucket = &self.buckets[idx];
        let cur_age = self.generation.load(Ordering::Relaxed);

        let mut replace_idx = 0usize;
        let mut lowest_priority = i32::MAX;
        let mut final_move = best_move;

        for (i, (k_atom, d_atom)) in bucket.slots.iter().enumerate() {
            let existing_data = d_atom.load(Ordering::Relaxed);
            if existing_data == 0 {
                replace_idx = i;
                break;
            }
            let existing_key = k_atom.load(Ordering::Relaxed);
            let (old_mv, _, _, old_depth, old_flag, old_pv, old_age) = Self::unpack(existing_data);

            // Exact position hit: update in place without evicting sibling entries!
            if (existing_key ^ existing_data) == hash {
                if final_move.is_none() {
                    final_move = old_mv;
                }
                let should_replace = old_age != cur_age
                    || flag == TT_EXACT
                    || depth + 2 >= old_depth
                    || old_flag != TT_EXACT
                    || (!old_pv && was_pv);
                if !should_replace {
                    return;
                }
                replace_idx = i;
                break;
            }

            // Compute replacement priority: prefer keeping deeper, PV, and current-generation entries
            let age_dist = ((cur_age as i32 - old_age as i32).rem_euclid(31)).min(16);
            let prio = old_depth as i32 - age_dist * 6 + if old_pv { 2 } else { 0 };
            if prio < lowest_priority {
                lowest_priority = prio;
                replace_idx = i;
            }
        }

        let adj_score =
            score_to_tt(score, ply).clamp(i16::MIN as i32 + 1, i16::MAX as i32 - 1) as i16;
        let packed = Self::pack(
            final_move,
            adj_score,
            static_eval,
            depth,
            flag,
            was_pv,
            cur_age,
        );
        let (k_atom, d_atom) = &bucket.slots[replace_idx];
        k_atom.store(hash ^ packed, Ordering::Relaxed);
        d_atom.store(packed, Ordering::Relaxed);
    }

    /// Approximate hash utilization in per-mille (0..1000) for UCI `info hashfull`.
    pub fn hashfull(&self) -> u16 {
        let sample_buckets = self.buckets.len().min(250);
        if sample_buckets == 0 {
            return 0;
        }
        let cur_age = self.generation.load(Ordering::Relaxed);
        let mut used = 0u32;
        for i in 0..sample_buckets {
            for (_, d_atom) in &self.buckets[i].slots {
                let data = d_atom.load(Ordering::Relaxed);
                if data != 0 {
                    let (_, _, _, _, flag, _, age) = Self::unpack(data);
                    if flag != 0 && age == cur_age {
                        used += 1;
                    }
                }
            }
        }
        let total = (sample_buckets * BUCKET_SLOTS) as u32;
        ((used * 1000) / total) as u16
    }
}

#[inline(always)]
fn score_to_tt(score: i32, ply: usize) -> i32 {
    if score > MATE_THRESHOLD {
        score + ply as i32
    } else if score < -MATE_THRESHOLD {
        score - ply as i32
    } else {
        score
    }
}

#[inline(always)]
fn score_from_tt(score: i32, ply: usize) -> i32 {
    if score > MATE_THRESHOLD {
        score - ply as i32
    } else if score < -MATE_THRESHOLD {
        score + ply as i32
    } else {
        score
    }
}
