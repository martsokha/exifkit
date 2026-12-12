//! The `encode` operation, timed with criterion: see `Operation::Encode` and
//! `README.md`.

use bench::{Operation, time};
use criterion::{Criterion, criterion_group, criterion_main};

fn bench(c: &mut Criterion) {
    time(c, Operation::Encode);
}

criterion_group!(benches, bench);
criterion_main!(benches);
