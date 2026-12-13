//! The `stream` operation, timed with criterion: see `Operation::Stream` and
//! `README.md`.

use bench::{Operation, time};
use criterion::{Criterion, criterion_group, criterion_main};

fn bench(c: &mut Criterion) {
    time(c, Operation::Stream);
}

criterion_group!(benches, bench);
criterion_main!(benches);
