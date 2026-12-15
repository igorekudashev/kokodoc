//! Random chains of changes, undoing and saving: a short version of `examples/stress.rs`.

mod common;

#[allow(dead_code)]
#[path = "../examples/stress.rs"]
mod stress;

use common::{book, temp};

#[test]
fn random_chains_end_well() {
    let (file, other) = (temp("chains.pdf"), temp("chains-other.pdf"));
    book(&file, 7, None);
    book(&other, 2, None);
    for round in 1..=10u64 {
        let seed = round.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        if let Err(problem) = stress::use_file(&file, seed, 25, vec![file.clone(), other.clone()], None) {
            panic!("seed {seed}: {problem}");
        }
    }
}
