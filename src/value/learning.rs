//! `LearningOptOutIn` (Exif 3.1): the copyright holder's intention on use
//! of the image for machine learning.
//!
//! The value is UNDEFINED bytes holding SHORTs in the block's byte order
//! (section 4.6.6.4.3, Figures 16 and 17): a set count `n`, then `n`
//! `(usage, intention)` pairs. So it is read and written through
//! [`Exif::learning_policy`] and [`Exif::set_learning_policy`], which know
//! the byte order, rather than [`Exif::get`] and [`Exif::set`].

use alloc::vec::Vec;
use core::fmt;

use crate::error::Result;
use crate::exif::Exif;
use crate::tag::{LearningIntention, LearningUsage, Tag};
use crate::tiff::ByteOrder;
use crate::value::{Value, ValueError};

/// A valid `LearningOptOutIn` value: an intention for all usages, then
/// intentions for specific ones.
///
/// The spec makes the tag invalid unless its first set is for
/// [`LearningUsage::All`] and no usage appears twice; this type cannot hold
/// a value that breaks either rule. The first set's intention applies to
/// every usage not listed, including ones later versions add.
///
/// ```
/// use exifkit::tag::{LearningIntention, LearningUsage};
/// use exifkit::value::LearningPolicy;
///
/// // Figure 17: opt-in for non-generative training, opt-out for use as
/// // foundation-model input, unspecified otherwise.
/// let policy = LearningPolicy::new(LearningIntention::Unspecified)
///     .with(LearningUsage::NonGenerativeTraining, LearningIntention::OptIn)?
///     .with(LearningUsage::FoundationModelInput, LearningIntention::OptOut)?;
/// assert_eq!(
///     policy.intention(LearningUsage::GenerativeTraining),
///     LearningIntention::Unspecified
/// );
/// # Ok::<(), exifkit::value::ValueError>(())
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(try_from = "Vec<Set>", into = "Vec<Set>"))]
pub struct LearningPolicy {
    /// The catch-all: the first set, for [`LearningUsage::All`].
    all: LearningIntention,
    /// The specific usages, in stored order, each once.
    usages: Vec<Set>,
}

/// One `(usage, intention)` set, as stored.
type Set = (LearningUsage, LearningIntention);

/// The catch-all usage's code.
const ALL: u16 = 0;

/// The most specific sets a policy holds: with the catch-all, as many as
/// the tag's SHORT count can say.
const MAX_USAGES: usize = u16::MAX as usize - 1;

impl LearningPolicy {
    /// A policy with `intention` for every usage.
    #[must_use]
    pub const fn new(intention: LearningIntention) -> Self {
        Self {
            all: intention,
            usages: Vec::new(),
        }
    }

    /// Adds `intention` for one specific usage. Usages compare by their
    /// code: `LearningUsage::Other(1)` is
    /// [`NonGenerativeTraining`](LearningUsage::NonGenerativeTraining).
    ///
    /// # Errors
    ///
    /// [`ValueError::Invalid`] for [`LearningUsage::All`], a usage the
    /// policy already lists (the spec allows each usage once, and the
    /// catch-all only first), or one set more than the tag's SHORT count
    /// can hold.
    pub fn with(
        mut self,
        usage: LearningUsage,
        intention: LearningIntention,
    ) -> Result<Self, ValueError> {
        let code = usage.to_u16();
        if code == ALL
            || self.usages.len() >= MAX_USAGES
            || self.usages.iter().any(|&(u, _)| u.to_u16() == code)
        {
            return Err(ValueError::Invalid);
        }
        self.usages.push((LearningUsage::from_u16(code), intention));
        Ok(self)
    }

    /// The intention for every usage not listed: the catch-all set's.
    #[must_use]
    pub const fn default_intention(&self) -> LearningIntention {
        self.all
    }

    /// The specific usages and their intentions, in stored order.
    #[must_use]
    pub fn usages(&self) -> &[(LearningUsage, LearningIntention)] {
        &self.usages
    }

    /// The intention for `usage`: its own set's, else the catch-all's.
    #[must_use]
    pub fn intention(&self, usage: LearningUsage) -> LearningIntention {
        let code = usage.to_u16();
        self.usages
            .iter()
            .find(|&&(u, _)| u.to_u16() == code)
            .map_or(self.all, |&(_, intention)| intention)
    }

    /// Builds a policy from its sets in stored order, checking the spec's
    /// rules: the first is for all usages, and no usage appears twice.
    fn from_sets(sets: Vec<Set>) -> Result<Self, ValueError> {
        check_codes(sets.iter().map(|&(usage, _)| usage.to_u16()))?;
        let mut sets = sets.into_iter();
        let (_, all) = sets.next().ok_or(ValueError::Invalid)?;
        // Canonical, so a usage given as `Other(n)` compares as its code.
        let usages = sets
            .map(|(u, i)| (LearningUsage::from_u16(u.to_u16()), i))
            .collect();
        Ok(Self { all, usages })
    }

    /// Checks the tag's bytes, stored in `order`, against the spec's layout
    /// and rules, without allocating: what reading does for every file.
    pub(crate) fn check(bytes: &[u8], order: ByteOrder) -> Result<(), ValueError> {
        check_codes(raw_sets(bytes, order)?.map(|(usage, _)| usage))
    }

    /// Decodes the tag's bytes, stored in `order`.
    pub(crate) fn decode(bytes: &[u8], order: ByteOrder) -> Result<Self, ValueError> {
        Self::check(bytes, order)?;
        let mut sets = raw_sets(bytes, order)?;
        let (_, all) = sets.next().ok_or(ValueError::Invalid)?;
        Ok(Self {
            all: LearningIntention::from_u16(all),
            usages: sets
                .map(|(u, i)| (LearningUsage::from_u16(u), LearningIntention::from_u16(i)))
                .collect(),
        })
    }

    /// The tag's bytes, in `order`.
    pub(crate) fn encode(&self, order: ByteOrder) -> Vec<u8> {
        let mut out = Vec::with_capacity(6 + 4 * self.usages.len());
        // At most `MAX_USAGES` specific sets: the count fits.
        let count = u16::try_from(1 + self.usages.len()).unwrap_or(u16::MAX);
        order.put_u16(&mut out, count);
        let all = (LearningUsage::All, self.all);
        for (usage, intention) in core::iter::once(all).chain(self.usages.iter().copied()) {
            order.put_u16(&mut out, usage.to_u16());
            order.put_u16(&mut out, intention.to_u16());
        }
        out
    }
}

/// The `(usage, intention)` codes of the tag's bytes, stored in `order`,
/// if the bytes have the spec's layout: a SHORT count, then that many
/// pairs of SHORTs.
fn raw_sets(
    bytes: &[u8],
    order: ByteOrder,
) -> Result<impl Iterator<Item = (u16, u16)> + '_, ValueError> {
    let (shorts, []) = bytes.as_chunks::<2>() else {
        return Err(ValueError::Invalid);
    };
    let Some((&count, sets)) = shorts.split_first() else {
        return Err(ValueError::Invalid);
    };
    let (sets, []) = sets.as_chunks::<2>() else {
        return Err(ValueError::Invalid);
    };
    if sets.is_empty() || sets.len() != usize::from(order.u16(count)) {
        return Err(ValueError::Invalid);
    }
    Ok(sets
        .iter()
        .map(move |&[usage, intention]| (order.u16(usage), order.u16(intention))))
}

/// Checks a policy's usage codes in stored order against the spec's rules:
/// the first is for all usages, no usage appears twice, and there are no
/// more than a SHORT count can say. A bitmap of the codes seen finds a
/// repeat in one pass and takes no allocation.
fn check_codes(mut codes: impl Iterator<Item = u16>) -> Result<(), ValueError> {
    if codes.next() != Some(ALL) {
        return Err(ValueError::Invalid);
    }
    // One bit per code; the catch-all's is set, as it may not come again.
    let mut seen = [0u64; 1 << 10];
    if let Some(word) = seen.first_mut() {
        *word = 1;
    }
    for (index, code) in codes.enumerate() {
        let bit = 1u64 << (code & 63);
        let word = seen
            .get_mut(usize::from(code >> 6))
            .ok_or(ValueError::Invalid)?;
        if index >= MAX_USAGES || *word & bit != 0 {
            return Err(ValueError::Invalid);
        }
        *word |= bit;
    }
    Ok(())
}

impl TryFrom<Vec<(LearningUsage, LearningIntention)>> for LearningPolicy {
    type Error = ValueError;

    /// The sets in stored order, checked against the spec's rules: the
    /// first is for all usages, and no usage appears twice.
    fn try_from(sets: Vec<(LearningUsage, LearningIntention)>) -> Result<Self, ValueError> {
        Self::from_sets(sets)
    }
}

impl From<LearningPolicy> for Vec<(LearningUsage, LearningIntention)> {
    /// The sets in stored order, the catch-all first.
    fn from(policy: LearningPolicy) -> Self {
        let mut sets = Vec::with_capacity(1 + policy.usages.len());
        sets.push((LearningUsage::All, policy.all));
        sets.extend(policy.usages);
        sets
    }
}

impl fmt::Display for LearningPolicy {
    /// `Opt-out; Generative AI/ML training: Opt-in`: the catch-all, then
    /// each specific usage.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.all)?;
        for (usage, intention) in &self.usages {
            write!(f, "; {usage}: {intention}")?;
        }
        Ok(())
    }
}

impl Exif {
    /// The `LearningOptOutIn` value, if present.
    ///
    /// # Errors
    ///
    /// [`ValueError::WrongType`] if the value is not UNDEFINED, and
    /// [`ValueError::Invalid`] if it breaks the spec's layout or rules (the
    /// reader reports those as
    /// [`DiagnosticKind::InvalidValue`](crate::diagnostic::DiagnosticKind::InvalidValue)).
    pub fn learning_policy(&self) -> Result<Option<LearningPolicy>, ValueError> {
        let Some(entry) = self.entry(Tag::LEARNING_OPT_OUT_IN) else {
            return Ok(None);
        };
        match entry.value() {
            Value::Undefined(bytes) => LearningPolicy::decode(bytes, self.byte_order).map(Some),
            other => Err(ValueError::WrongType { found: other.ty() }),
        }
    }

    /// Sets `LearningOptOutIn`, in the model's byte order. Returns the
    /// previous value.
    ///
    /// # Errors
    ///
    /// As [`Exif::set`].
    pub fn set_learning_policy(&mut self, policy: &LearningPolicy) -> Result<Option<Value>> {
        let bytes = policy.encode(self.byte_order);
        self.set(Tag::LEARNING_OPT_OUT_IN, Value::Undefined(bytes))
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::ToString;

    use super::*;
    use crate::tag::{LearningIntention as I, LearningUsage as U};

    fn figure_17() -> LearningPolicy {
        LearningPolicy::new(I::Unspecified)
            .with(U::NonGenerativeTraining, I::OptIn)
            .unwrap()
            .with(U::FoundationModelInput, I::OptOut)
            .unwrap()
    }

    #[test]
    fn figure_17_round_trips_in_both_byte_orders() {
        let policy = figure_17();
        for order in [ByteOrder::BigEndian, ByteOrder::LittleEndian] {
            let bytes = policy.encode(order);
            assert_eq!(bytes.len(), 2 + 4 * 3);
            assert_eq!(LearningPolicy::decode(&bytes, order), Ok(policy.clone()));
        }
        assert_eq!(
            policy.encode(ByteOrder::BigEndian),
            [0, 3, 0, 0, 0, 2, 0, 1, 0, 1, 0, 4, 0, 0]
        );
        assert_eq!(policy.intention(U::NonGenerativeTraining), I::OptIn);
        assert_eq!(policy.intention(U::DataMining), I::Unspecified);
        assert_eq!(policy.intention(U::Other(9)), I::Unspecified);
        assert_eq!(
            policy.to_string(),
            "Unspecified; Non-generative AI/ML training: Opt-in; \
             Input to a foundation model (inference): Opt-out"
        );
    }

    #[test]
    fn the_spec_rules_are_enforced() {
        let be = ByteOrder::BigEndian;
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
                LearningPolicy::decode(bytes, be),
                Err(ValueError::Invalid),
                "{bytes:?}"
            );
        }
        assert!(
            LearningPolicy::new(I::OptOut)
                .with(U::All, I::OptIn)
                .is_err()
        );
        assert!(LearningPolicy::try_from(alloc::vec![(U::DataMining, I::OptIn)]).is_err());
        // Reserved values are kept.
        let reserved = LearningPolicy::decode(&[0, 2, 0, 0, 0, 7, 0, 9, 0, 1], be).unwrap();
        assert_eq!(reserved.default_intention(), I::Other(7));
        assert_eq!(reserved.usages(), [(U::Other(9), I::OptIn)]);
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
        let policy = LearningPolicy::decode(&bytes, ByteOrder::BigEndian).unwrap();
        assert_eq!(policy.usages().len(), usize::from(u16::MAX) - 1);
        assert_eq!(policy.encode(ByteOrder::BigEndian), bytes);
        // The same with one usage twice is refused.
        let last = bytes.len() - 4;
        bytes[last..last + 2].copy_from_slice(&7u16.to_be_bytes());
        assert_eq!(
            LearningPolicy::decode(&bytes, ByteOrder::BigEndian),
            Err(ValueError::Invalid)
        );
    }

    #[test]
    fn usages_compare_by_their_code() {
        let policy = LearningPolicy::new(I::OptOut)
            .with(U::Other(1), I::OptIn)
            .unwrap();
        assert_eq!(policy.usages(), [(U::NonGenerativeTraining, I::OptIn)]);
        assert_eq!(policy.intention(U::NonGenerativeTraining), I::OptIn);
        assert_eq!(policy.intention(U::Other(1)), I::OptIn);
        assert!(
            policy
                .clone()
                .with(U::NonGenerativeTraining, I::OptOut)
                .is_err()
        );
        // `Other(0)` is the catch-all's code.
        assert!(policy.with(U::Other(0), I::OptIn).is_err());
        let sets = alloc::vec![
            (U::Other(0), I::OptIn),
            (U::Other(2), I::OptOut),
            (U::GenerativeTraining, I::OptIn)
        ];
        assert_eq!(LearningPolicy::try_from(sets), Err(ValueError::Invalid));
        let canonical = LearningPolicy::try_from(alloc::vec![
            (U::Other(0), I::OptIn),
            (U::Other(3), I::OptOut)
        ])
        .unwrap();
        assert_eq!(canonical.usages(), [(U::DataMining, I::OptOut)]);
    }

    #[test]
    fn a_policy_holds_no_more_sets_than_its_count_can_say() {
        // Every code: 65 536 sets, one more than a SHORT count holds.
        let every: alloc::vec::Vec<_> =
            (0..=u16::MAX).map(|u| (U::from_u16(u), I::OptIn)).collect();
        assert_eq!(
            LearningPolicy::try_from(every.clone()),
            Err(ValueError::Invalid)
        );
        // One fewer is the most there can be, and it round-trips.
        let most = LearningPolicy::try_from(every[..every.len() - 1].to_vec()).unwrap();
        let bytes = most.encode(ByteOrder::LittleEndian);
        assert_eq!(bytes[..2], u16::MAX.to_le_bytes());
        assert_eq!(
            LearningPolicy::decode(&bytes, ByteOrder::LittleEndian),
            Ok(most.clone())
        );
        assert_eq!(
            most.with(U::Other(u16::MAX), I::OptIn),
            Err(ValueError::Invalid)
        );
    }

    #[test]
    fn the_model_reads_and_writes_it_in_its_byte_order() {
        let mut exif = Exif::new();
        exif.set_learning_policy(&figure_17()).unwrap();
        assert_eq!(exif.learning_policy(), Ok(Some(figure_17())));
        exif.set(
            Tag::LEARNING_OPT_OUT_IN,
            Value::Undefined(alloc::vec![0, 0]),
        )
        .unwrap();
        assert_eq!(exif.learning_policy(), Err(ValueError::Invalid));
    }
}
