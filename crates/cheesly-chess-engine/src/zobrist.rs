use std::sync::OnceLock;

pub struct ZobristKeys {
    pub pieces: [[u64; 64]; 12],
    pub side: u64,
    pub castling: [u64; 16],
    pub ep_file: [u64; 8],
}

static KEYS: OnceLock<ZobristKeys> = OnceLock::new();

#[inline(always)]
pub fn zobrist() -> &'static ZobristKeys {
    KEYS.get_or_init(ZobristKeys::init)
}

impl ZobristKeys {
    fn init() -> Self {
        let mut seed = 0xC4EE_5170_9E37_79B9u64;
        let mut next = || {
            seed = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = seed;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        };

        let mut pieces = [[0u64; 64]; 12];
        for row in &mut pieces {
            for cell in row.iter_mut() {
                *cell = next();
            }
        }
        let side = next();
        let mut castling = [0u64; 16];
        for c in &mut castling {
            *c = next();
        }
        let mut ep_file = [0u64; 8];
        for e in &mut ep_file {
            *e = next();
        }

        Self {
            pieces,
            side,
            castling,
            ep_file,
        }
    }
}
