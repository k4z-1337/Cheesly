use std::sync::OnceLock;

pub const FILE_A: u64 = 0x0101_0101_0101_0101;
pub const FILE_H: u64 = 0x8080_8080_8080_8080;
pub const RANK_1: u64 = 0x0000_0000_0000_00FF;
pub const RANK_2: u64 = 0x0000_0000_0000_FF00;
pub const RANK_7: u64 = 0x00FF_0000_0000_0000;
pub const RANK_8: u64 = 0xFF00_0000_0000_0000;

pub const FILE_MASKS: [u64; 8] = [
    FILE_A,
    FILE_A << 1,
    FILE_A << 2,
    FILE_A << 3,
    FILE_A << 4,
    FILE_A << 5,
    FILE_A << 6,
    FILE_A << 7,
];

pub const RANK_MASKS: [u64; 8] = [
    RANK_1,
    RANK_1 << 8,
    RANK_1 << 16,
    RANK_1 << 24,
    RANK_1 << 32,
    RANK_1 << 40,
    RANK_1 << 48,
    RANK_1 << 56,
];

#[inline(always)]
pub fn pop_lsb(bb: &mut u64) -> usize {
    let sq = bb.trailing_zeros() as usize;
    *bb &= *bb - 1;
    sq
}

#[derive(Copy, Clone)]
#[allow(dead_code)]
struct MagicEntry {
    mask: u64,
    magic: u64,
    shift: u32,
    offset: usize,
}

pub struct AttackTables {
    pub knight: [u64; 64],
    pub king: [u64; 64],
    pub pawn: [[u64; 64]; 2],
    rook_magics: [MagicEntry; 64],
    bishop_magics: [MagicEntry; 64],
    rook_table: Vec<u64>,
    bishop_table: Vec<u64>,
    pub passed_pawn_mask: [[u64; 64]; 2],
    pub adjacent_files: [u64; 8],
}

static TABLES: OnceLock<AttackTables> = OnceLock::new();

#[inline(always)]
pub fn tables() -> &'static AttackTables {
    TABLES.get_or_init(AttackTables::init)
}

impl AttackTables {
    fn init() -> Self {
        let mut knight = [0u64; 64];
        let mut king = [0u64; 64];
        let mut pawn = [[0u64; 64]; 2];
        let mut passed_pawn_mask = [[0u64; 64]; 2];
        let mut adjacent_files = [0u64; 8];

        for (f, slot) in adjacent_files.iter_mut().enumerate() {
            let mut m = 0u64;
            if f > 0 {
                m |= FILE_MASKS[f - 1];
            }
            if f < 7 {
                m |= FILE_MASKS[f + 1];
            }
            *slot = m;
        }

        for sq in 0..64 {
            let r = (sq >> 3) as i32;
            let f = (sq & 7) as i32;

            // Knight leaps
            let k_offsets = [
                (-2, -1),
                (-2, 1),
                (-1, -2),
                (-1, 2),
                (1, -2),
                (1, 2),
                (2, -1),
                (2, 1),
            ];
            let mut kn = 0u64;
            for (dr, df) in k_offsets {
                let nr = r + dr;
                let nf = f + df;
                if (0..8).contains(&nr) && (0..8).contains(&nf) {
                    kn |= 1u64 << ((nr * 8 + nf) as usize);
                }
            }
            knight[sq] = kn;

            // King steps
            let mut kg = 0u64;
            for dr in -1..=1 {
                for df in -1..=1 {
                    if dr == 0 && df == 0 {
                        continue;
                    }
                    let nr = r + dr;
                    let nf = f + df;
                    if (0..8).contains(&nr) && (0..8).contains(&nf) {
                        kg |= 1u64 << ((nr * 8 + nf) as usize);
                    }
                }
            }
            king[sq] = kg;

            // Pawn attacks (index 0 = White attacking upward, index 1 = Black attacking downward)
            let mut wp = 0u64;
            if r < 7 {
                if f > 0 {
                    wp |= 1u64 << (((r + 1) * 8 + (f - 1)) as usize);
                }
                if f < 7 {
                    wp |= 1u64 << (((r + 1) * 8 + (f + 1)) as usize);
                }
            }
            pawn[0][sq] = wp;

            let mut bp = 0u64;
            if r > 0 {
                if f > 0 {
                    bp |= 1u64 << (((r - 1) * 8 + (f - 1)) as usize);
                }
                if f < 7 {
                    bp |= 1u64 << (((r - 1) * 8 + (f + 1)) as usize);
                }
            }
            pawn[1][sq] = bp;

            // Passed pawn front span masks (same file + adjacent files strictly ahead)
            let file_span = FILE_MASKS[f as usize] | adjacent_files[f as usize];
            let mut white_ahead = 0u64;
            for rr in (r + 1)..8 {
                white_ahead |= RANK_MASKS[rr as usize];
            }
            passed_pawn_mask[0][sq] = file_span & white_ahead;

            let mut black_ahead = 0u64;
            for rr in 0..r {
                black_ahead |= RANK_MASKS[rr as usize];
            }
            passed_pawn_mask[1][sq] = file_span & black_ahead;
        }

        // Build plain magic bitboards for O(1) sliding attacks
        let mut rng = 0x5EED_CAFE_BABE_1337u64;
        let (rook_magics, rook_table) = build_slider_magics(true, &mut rng);
        let (bishop_magics, bishop_table) = build_slider_magics(false, &mut rng);

        Self {
            knight,
            king,
            pawn,
            rook_magics,
            bishop_magics,
            rook_table,
            bishop_table,
            passed_pawn_mask,
            adjacent_files,
        }
    }

    #[inline(always)]
    pub fn rook_attacks(&self, sq: usize, occ: u64) -> u64 {
        let entry = &self.rook_magics[sq];
        #[cfg(all(target_arch = "x86_64", target_feature = "bmi2"))]
        let idx = unsafe { core::arch::x86_64::_pext_u64(occ, entry.mask) as usize };
        #[cfg(not(all(target_arch = "x86_64", target_feature = "bmi2")))]
        let idx = (((occ & entry.mask).wrapping_mul(entry.magic)) >> entry.shift) as usize;
        self.rook_table[entry.offset + idx]
    }

    #[inline(always)]
    pub fn bishop_attacks(&self, sq: usize, occ: u64) -> u64 {
        let entry = &self.bishop_magics[sq];
        #[cfg(all(target_arch = "x86_64", target_feature = "bmi2"))]
        let idx = unsafe { core::arch::x86_64::_pext_u64(occ, entry.mask) as usize };
        #[cfg(not(all(target_arch = "x86_64", target_feature = "bmi2")))]
        let idx = (((occ & entry.mask).wrapping_mul(entry.magic)) >> entry.shift) as usize;
        self.bishop_table[entry.offset + idx]
    }

    #[inline(always)]
    pub fn queen_attacks(&self, sq: usize, occ: u64) -> u64 {
        self.rook_attacks(sq, occ) | self.bishop_attacks(sq, occ)
    }
}

#[allow(dead_code)]
fn next_rand(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    *state = x;
    x.wrapping_mul(0x2545_F491_4F6C_DD1D)
}

#[allow(dead_code)]
fn random_sparse_u64(rng: &mut u64) -> u64 {
    next_rand(rng) & next_rand(rng) & next_rand(rng)
}

fn rook_mask(sq: usize) -> u64 {
    let r = sq >> 3;
    let f = sq & 7;
    let mut m = 0u64;
    for rr in (r + 1)..7 {
        m |= 1u64 << (rr * 8 + f);
    }
    for rr in (1..r).rev() {
        m |= 1u64 << (rr * 8 + f);
    }
    for ff in (f + 1)..7 {
        m |= 1u64 << (r * 8 + ff);
    }
    for ff in (1..f).rev() {
        m |= 1u64 << (r * 8 + ff);
    }
    m
}

fn bishop_mask(sq: usize) -> u64 {
    let r = (sq >> 3) as i32;
    let f = (sq & 7) as i32;
    let mut m = 0u64;
    for (dr, df) in [(1, 1), (1, -1), (-1, 1), (-1, -1)] {
        let mut nr = r + dr;
        let mut nf = f + df;
        while nr > 0 && nr < 7 && nf > 0 && nf < 7 {
            m |= 1u64 << ((nr * 8 + nf) as usize);
            nr += dr;
            nf += df;
        }
    }
    m
}

fn rook_attacks_slow(sq: usize, occ: u64) -> u64 {
    let r = (sq >> 3) as i32;
    let f = (sq & 7) as i32;
    let mut att = 0u64;
    for (dr, df) in [(1, 0), (-1, 0), (0, 1), (0, -1)] {
        let mut nr = r + dr;
        let mut nf = f + df;
        while (0..8).contains(&nr) && (0..8).contains(&nf) {
            let bit = 1u64 << ((nr * 8 + nf) as usize);
            att |= bit;
            if (occ & bit) != 0 {
                break;
            }
            nr += dr;
            nf += df;
        }
    }
    att
}

fn bishop_attacks_slow(sq: usize, occ: u64) -> u64 {
    let r = (sq >> 3) as i32;
    let f = (sq & 7) as i32;
    let mut att = 0u64;
    for (dr, df) in [(1, 1), (1, -1), (-1, 1), (-1, -1)] {
        let mut nr = r + dr;
        let mut nf = f + df;
        while (0..8).contains(&nr) && (0..8).contains(&nf) {
            let bit = 1u64 << ((nr * 8 + nf) as usize);
            att |= bit;
            if (occ & bit) != 0 {
                break;
            }
            nr += dr;
            nf += df;
        }
    }
    att
}

fn build_slider_magics(is_rook: bool, rng: &mut u64) -> ([MagicEntry; 64], Vec<u64>) {
    let mut entries = [MagicEntry {
        mask: 0,
        magic: 0,
        shift: 0,
        offset: 0,
    }; 64];
    let mut table = Vec::with_capacity(if is_rook { 102_400 } else { 5_248 });

    let mut occupancies = Vec::with_capacity(4096);
    let mut attacks = Vec::with_capacity(4096);

    for (sq, entry_slot) in entries.iter_mut().enumerate() {
        let mask = if is_rook {
            rook_mask(sq)
        } else {
            bishop_mask(sq)
        };
        let bits = mask.count_ones();
        let shift = 64 - bits;
        let size = 1usize << bits;

        // Enumerate all occupancy subsets via Carry-Rippler trick
        occupancies.clear();
        attacks.clear();
        let mut sub = 0u64;
        loop {
            occupancies.push(sub);
            attacks.push(if is_rook {
                rook_attacks_slow(sq, sub)
            } else {
                bishop_attacks_slow(sq, sub)
            });
            sub = sub.wrapping_sub(mask) & mask;
            if sub == 0 {
                break;
            }
        }

        let mut used = vec![u64::MAX; size];
        #[cfg(all(target_arch = "x86_64", target_feature = "bmi2"))]
        let magic = {
            let _ = rng;
            for i in 0..occupancies.len() {
                let idx = unsafe { core::arch::x86_64::_pext_u64(occupancies[i], mask) as usize };
                used[idx] = attacks[i];
            }
            0u64
        };
        #[cfg(not(all(target_arch = "x86_64", target_feature = "bmi2")))]
        let magic = loop {
            let candidate = random_sparse_u64(rng);
            if (mask.wrapping_mul(candidate) & 0xFF00_0000_0000_0000).count_ones() < 6 {
                continue;
            }
            used.fill(u64::MAX);
            let mut fail = false;
            for i in 0..occupancies.len() {
                let idx = ((occupancies[i].wrapping_mul(candidate)) >> shift) as usize;
                let existing = used[idx];
                if existing == u64::MAX {
                    used[idx] = attacks[i];
                } else if existing != attacks[i] {
                    fail = true;
                    break;
                }
            }
            if !fail {
                break candidate;
            }
        };

        let offset = table.len();
        table.extend(used.iter().map(|&v| if v == u64::MAX { 0 } else { v }));
        *entry_slot = MagicEntry {
            mask,
            magic,
            shift,
            offset,
        };
    }

    (entries, table)
}
