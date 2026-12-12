//! The `read` operation, timed with criterion: see `Operation::Read` and
//! `README.md`.

use bench::{Operation, time};
use criterion::{Criterion, criterion_group, criterion_main};

fn bench(c: &mut Criterion) {
    time(c, Operation::Read);
}

criterion_group!(benches, bench);
criterion_main!(benches);
