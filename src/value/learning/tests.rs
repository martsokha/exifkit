use alloc::string::ToString;

use super::*;
use crate::exif::Exif;
use crate::tag;
use crate::tag::{LearningIntention, LearningUsage, Tag};
use crate::value::Value;

fn figure_17() -> LearningPolicy {
    LearningPolicy::new(LearningIntention::Unspecified)
        .with(
            LearningUsage::NonGenerativeTraining,
            LearningIntention::OptIn,
        )
        .unwrap()
        .with(
            LearningUsage::FoundationModelInput,
            LearningIntention::OptOut,
        )
        .unwrap()
}

#[test]
fn figure_17_round_trips_in_both_byte_orders() {
    let policy = figure_17();
    for order in [ByteOrder::BigEndian, ByteOrder::LittleEndian] {
        let bytes = policy.to_bytes(order);
        assert_eq!(bytes.len(), 2 + 4 * 3);
        assert_eq!(
            LearningPolicy::from_bytes(&bytes, order),
            Ok(policy.clone())
        );
    }
    assert_eq!(
        policy.to_bytes(ByteOrder::BigEndian),
        [0, 3, 0, 0, 0, 2, 0, 1, 0, 1, 0, 4, 0, 0]
    );
    assert_eq!(
        policy.intention(LearningUsage::NonGenerativeTraining),
        LearningIntention::OptIn
    );
    assert_eq!(
        policy.intention(LearningUsage::DataMining),
        LearningIntention::Unspecified
    );
    assert_eq!(
        policy.intention(LearningUsage::Other(9)),
        LearningIntention::Unspecified
    );
    assert_eq!(
        policy.to_string(),
        "Unspecified; Non-generative AI/ML training: Opt-in; \
         Input to a foundation model (inference): Opt-out"
    );
}

#[test]
fn the_spec_rules_are_enforced() {
    let invalid = [
        &[][..],
        &[0, 0],                                     // no sets
        &[0, 1, 0, 0, 0],                            // wrong length
        &[0, 1, 0, 0, 0, 1, 0],                      // wrong length
        &[0, 1, 0, 2, 0, 1],                         // first set not for all usages
        &[0, 2, 0, 0, 0, 1, 0, 0, 0, 1],             // usage 0 twice
        &[0, 3, 0, 0, 0, 1, 0, 2, 0, 0, 0, 2, 0, 1], // usage 2 twice
    ];
    for bytes in invalid {
        assert_eq!(
            LearningPolicy::from_bytes(bytes, ByteOrder::BigEndian),
            Err(ValueError::Invalid),
            "{bytes:?}"
        );
    }
    assert!(
        LearningPolicy::new(LearningIntention::OptOut)
            .with(LearningUsage::All, LearningIntention::OptIn)
            .is_err()
    );
    assert!(
        LearningPolicy::try_from(alloc::vec![(
            LearningUsage::DataMining,
            LearningIntention::OptIn
        )])
        .is_err()
    );
    // Reserved values are kept.
    let reserved =
        LearningPolicy::from_bytes(&[0, 2, 0, 0, 0, 7, 0, 9, 0, 1], ByteOrder::BigEndian).unwrap();
    assert_eq!(reserved.default_intention(), LearningIntention::Other(7));
    assert_eq!(
        reserved.usages(),
        [(LearningUsage::Other(9), LearningIntention::OptIn)]
    );
}

#[test]
fn the_largest_policy_decodes_quickly() {
    // 65 535 sets, every usage once: a pairwise duplicate check would
    // compare two billion pairs.
    let mut bytes = alloc::vec::Vec::new();
    bytes.extend_from_slice(&u16::MAX.to_be_bytes());
    for usage in 0..u16::MAX {
        bytes.extend_from_slice(&usage.to_be_bytes());
        bytes.extend_from_slice(&[0, 1]);
    }
    let policy = LearningPolicy::from_bytes(&bytes, ByteOrder::BigEndian).unwrap();
    assert_eq!(policy.usages().len(), usize::from(u16::MAX) - 1);
    assert_eq!(policy.to_bytes(ByteOrder::BigEndian), bytes);
    // The same with one usage twice is refused.
    let last = bytes.len() - 4;
    bytes[last..last + 2].copy_from_slice(&7u16.to_be_bytes());
    assert_eq!(
        LearningPolicy::from_bytes(&bytes, ByteOrder::BigEndian),
        Err(ValueError::Invalid)
    );
}

#[test]
fn usages_compare_by_their_code() {
    let policy = LearningPolicy::new(LearningIntention::OptOut)
        .with(LearningUsage::Other(1), LearningIntention::OptIn)
        .unwrap();
    assert_eq!(
        policy.usages(),
        [(
            LearningUsage::NonGenerativeTraining,
            LearningIntention::OptIn
        )]
    );
    assert_eq!(
        policy.intention(LearningUsage::NonGenerativeTraining),
        LearningIntention::OptIn
    );
    assert_eq!(
        policy.intention(LearningUsage::Other(1)),
        LearningIntention::OptIn
    );
    assert!(
        policy
            .clone()
            .with(
                LearningUsage::NonGenerativeTraining,
                LearningIntention::OptOut
            )
            .is_err()
    );
    // `Other(0)` is the catch-all's code.
    assert!(
        policy
            .with(LearningUsage::Other(0), LearningIntention::OptIn)
            .is_err()
    );
    let sets = alloc::vec![
        (LearningUsage::Other(0), LearningIntention::OptIn),
        (LearningUsage::Other(2), LearningIntention::OptOut),
        (LearningUsage::GenerativeTraining, LearningIntention::OptIn)
    ];
    assert_eq!(LearningPolicy::try_from(sets), Err(ValueError::Invalid));
    let canonical = LearningPolicy::try_from(alloc::vec![
        (LearningUsage::Other(0), LearningIntention::OptIn),
        (LearningUsage::Other(3), LearningIntention::OptOut)
    ])
    .unwrap();
    assert_eq!(
        canonical.usages(),
        [(LearningUsage::DataMining, LearningIntention::OptOut)]
    );
}

#[test]
fn a_policy_holds_no_more_sets_than_its_count_can_say() {
    // Every code: 65 536 sets, one more than a SHORT count holds.
    let every: alloc::vec::Vec<_> = (0..=u16::MAX)
        .map(|u| (LearningUsage::from_u16(u), LearningIntention::OptIn))
        .collect();
    assert_eq!(
        LearningPolicy::try_from(every.clone()),
        Err(ValueError::Invalid)
    );
    // One fewer is the most there can be, and it round-trips.
    let most = LearningPolicy::try_from(every[..every.len() - 1].to_vec()).unwrap();
    let bytes = most.to_bytes(ByteOrder::LittleEndian);
    assert_eq!(bytes[..2], u16::MAX.to_le_bytes());
    assert_eq!(
        LearningPolicy::from_bytes(&bytes, ByteOrder::LittleEndian),
        Ok(most.clone())
    );
    assert_eq!(
        most.with(LearningUsage::Other(u16::MAX), LearningIntention::OptIn),
        Err(ValueError::Invalid)
    );
}

#[test]
fn the_model_reads_and_writes_it_in_its_byte_order() {
    let mut exif = Exif::new();
    exif.set(tag::LEARNING_OPT_OUT_IN, figure_17()).unwrap();
    assert_eq!(exif.get(tag::LEARNING_OPT_OUT_IN), Ok(Some(figure_17())));
    exif.set_tag(
        Tag::LEARNING_OPT_OUT_IN,
        Value::Undefined(alloc::vec![0, 0]),
    )
    .unwrap();
    assert_eq!(exif.get(tag::LEARNING_OPT_OUT_IN), Err(ValueError::Invalid));
}
