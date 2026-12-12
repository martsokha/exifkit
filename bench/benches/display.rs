//! The `display` operation, timed with criterion: see `Operation::Display` and
//! `README.md`.

use bench::{Operation, time};
use criterion::{Criterion, criterion_group, criterion_main};

fn bench(c: &mut Criterion) {
    time(c, Operation::Display);
}

criterion_group!(benches, bench);
criterion_main!(benches);
